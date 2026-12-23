//! Looks for people, and asks the server about their passwords.

use crate::config::{LdapConfig, Tls, filled};
use crate::error::DirectoryError;
use ironwire_security::AuthUser;
use ironwire_security::turns::Turns;
use ironwire_web::PeerAddr;
use ironwire_web::settings::invalid;
use ldap3::{Ldap, LdapConnAsync, LdapConnSettings, LdapError, LdapResult, Scope, SearchEntry, SearchOptions};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls::{ClientConfig, RootCertStore};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use tokio::task::AbortHandle;
use tokio::time::timeout;
use url::Url;

/// More than anybody types.
const MOST_NAME: usize = 256;
const MOST_PASSWORD: usize = 1024;
/// More than anybody has, so that nobody loses a role without a word.
const MOST_GROUPS: i32 = 1000;

/// Somebody in the directory.
#[derive(Clone, Debug)]
pub struct Person {
    /// The value of `LDAP_ID_ATTRIBUTE`. If it is anything but visible ASCII, it is `0x` and
    /// hexadecimal digits.
    pub id: String,
    /// Where the person is in the directory. It changes with the name.
    pub dn: String,
    /// The names of the groups.
    pub groups: Vec<String>,
    attributes: HashMap<String, Vec<String>>,
    base: Arc<str>,
}

impl Person {
    /// The first value of one of `LDAP_ATTRIBUTES`, in upper or lower case.
    pub fn attribute(&self, name: &str) -> Option<&str> {
        let values = self.attributes.iter().find(|it| it.0.eq_ignore_ascii_case(name))?.1;
        values.first().map(String::as_str)
    }

    /// For `Sessions::begin`: the subject is `id`, and each group is a role.
    pub fn user(&self) -> AuthUser {
        AuthUser::new(format!("ldap:{}", self.base), &self.id, self.groups.clone())
    }
}

/// The people of an LDAP server. To clone it is cheap, and gives the same one.
///
/// Each sign-in has a connection of its own, so that nobody gets what another one may see.
#[derive(Clone)]
pub struct Directory(Arc<Inner>);

struct Inner {
    config: LdapConfig,
    url: Url,
    settings: LdapConnSettings,
    base: Arc<str>,
    turns: Turns,
}

/// A connection, which ends when this is dropped.
struct Line {
    ldap: Ldap,
    driver: AbortHandle,
}

impl Drop for Line {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

fn unreachable(error: LdapError) -> DirectoryError {
    // The text can have the name of the server in it, and nothing of the user.
    tracing::warn!(%error, "the directory does not answer");
    DirectoryError::Unreachable
}

impl Directory {
    /// This does not reach for the server yet.
    pub fn new(config: &LdapConfig) -> io::Result<Directory> {
        let url = config.check()?;
        let mut roots = RootCertStore::empty();
        match &config.ca_file {
            Some(file) => {
                let certificates = CertificateDer::pem_file_iter(file).and_then(Iterator::collect::<Result<Vec<_>, _>>);
                for it in certificates.map_err(|_| invalid("cannot read LDAP_CA_FILE"))? {
                    roots.add(it).map_err(|_| invalid("LDAP_CA_FILE has something else than certificates"))?;
                }
                if roots.is_empty() {
                    return Err(invalid("LDAP_CA_FILE has no certificate"));
                }
            }
            None => {
                roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            }
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions();
        let tls = tls.map_err(io::Error::other)?.with_root_certificates(roots).with_no_client_auth();
        let settings = LdapConnSettings::new()
            .set_conn_timeout(config.timeout)
            .set_config(Arc::new(tls))
            .set_starttls(config.tls == Tls::StartTls);
        Ok(Directory(Arc::new(Inner {
            url,
            settings,
            base: config.user_base.as_str().into(),
            turns: Turns::new(config.connections, config.sign_ins_per_address),
            config: config.clone(),
        })))
    }

    /// Who has this name and this password. `None` if nobody does, without saying which
    /// of them is wrong, or if the server does not let this person in.
    ///
    /// `peer` is who asks, as a handler gets it: one address has only a few of the places, so
    /// that it does not keep the others out. `None` is for somebody without an address.
    ///
    /// **It does not count how often somebody tries**: that is for the server, or for
    /// a limit before the application.
    pub async fn sign_in(
        &self,
        peer: Option<PeerAddr>,
        name: &str,
        password: &str,
    ) -> Result<Option<Person>, DirectoryError> {
        // To a server, a sign-in without a password is one of a visitor, and good.
        if password.is_empty() || password.len() > MOST_PASSWORD || !is_name(name) {
            return Ok(None);
        }
        self.within(peer, async {
            let mut line = self.line().await?;
            let person = self.look_for(&mut line, name).await?;
            // For nobody too, so that the number of questions does not say who is there.
            let nobody = format!("cn=nobody,{}", self.0.config.user_base);
            if person.is_none() {
                self.groups_of(&mut line, &nobody).await?;
            }
            let dn = person.as_ref().map_or(&nobody, |it| &it.dn);
            let is_good = is_password(line.ldap.simple_bind(dn, password).await.map_err(unreachable)?)?;
            Ok(person.filter(|_| is_good))
        })
        .await
    }

    /// Who has this name, without a password: **this is no sign-in**.
    pub async fn find(&self, name: &str) -> Result<Option<Person>, DirectoryError> {
        if !is_name(name) {
            return Ok(None);
        }
        self.within(None, async { self.look_for(&mut self.line().await?, name).await }).await
    }

    /// Whether the server is there and takes `LDAP_BIND_DN`, for a check of the health.
    pub async fn check(&self) -> Result<(), DirectoryError> {
        self.within(None, async { self.line().await.map(drop) }).await
    }

    async fn within<T>(
        &self,
        peer: Option<PeerAddr>,
        work: impl Future<Output = Result<T, DirectoryError>>,
    ) -> Result<T, DirectoryError> {
        let all = async {
            let turn = self.0.turns.wait(peer, self.0.config.timeout / 2).await;
            let _turn = turn.ok_or(DirectoryError::Busy)?;
            work.await
        };
        timeout(self.0.config.timeout, all).await.unwrap_or(Err(DirectoryError::Unreachable))
    }

    /// A new connection on which the application is known.
    async fn line(&self) -> Result<Line, DirectoryError> {
        let (connection, ldap) =
            LdapConnAsync::from_url_with_settings(self.0.settings.clone(), &self.0.url).await.map_err(unreachable)?;
        let driver = tokio::spawn(async move {
            // Who waits for an answer gets an error of its own.
            let _ = connection.drive().await;
        });
        let mut line = Line { ldap, driver: driver.abort_handle() };
        if let Some((dn, password)) = &self.0.config.login {
            let answer = line.ldap.simple_bind(dn, password).await.map_err(unreachable)?;
            if !is_password(answer)? {
                return Err(DirectoryError::Login);
            }
        }
        Ok(line)
    }

    async fn look_for(&self, line: &mut Line, name: &str) -> Result<Option<Person>, DirectoryError> {
        let config = &self.0.config;
        let mut wanted: Vec<&str> = config.attributes.iter().map(String::as_str).collect();
        wanted.push(&config.id_attribute);
        let filter = filled(&config.user_filter, "{name}", name);
        let mut found = search(line, &config.user_base, &filter, &wanted, 2).await?;
        let Some(entry) = found.pop() else { return Ok(None) };
        if !found.is_empty() {
            return Err(DirectoryError::Ambiguous);
        }
        // A sign-in without a name would be one of a visitor too.
        if entry.dn.is_empty() {
            return Err(DirectoryError::NoId);
        }
        let groups = self.groups_of(line, &entry.dn).await?;
        let id = id_of(&entry, &config.id_attribute).ok_or(DirectoryError::NoId)?;
        Ok(Some(Person { id, dn: entry.dn, groups, attributes: entry.attrs, base: self.0.base.clone() }))
    }

    async fn groups_of(&self, line: &mut Line, dn: &str) -> Result<Vec<String>, DirectoryError> {
        let config = &self.0.config;
        let Some(base) = &config.group_base else { return Ok(Vec::new()) };
        let filter = filled(&config.group_filter, "{dn}", dn);
        let mut groups = Vec::new();
        for group in search(line, base, &filter, &[&config.group_name], MOST_GROUPS).await? {
            let names = group.attrs.into_iter().filter(|it| it.0.eq_ignore_ascii_case(&config.group_name));
            groups.extend(names.flat_map(|it| it.1));
        }
        groups.sort();
        groups.dedup();
        Ok(groups)
    }
}

fn is_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MOST_NAME && !name.chars().any(char::is_control)
}

/// Whether the server let somebody in. An error is one that says nothing about them.
fn is_password(answer: LdapResult) -> Result<bool, DirectoryError> {
    match answer.rc {
        0 => Ok(true),
        // The password is wrong; nobody is there; there is no password; the account is
        // locked or closed.
        49 | 32 | 48 | 19 | 53 => {
            tracing::debug!(code = answer.rc, "the directory did not let somebody in");
            Ok(false)
        }
        code => Err(DirectoryError::Refused(code)),
    }
}

/// The only value there is.
fn id_of(entry: &SearchEntry, name: &str) -> Option<String> {
    let texts = entry.attrs.iter().filter(|it| it.0.eq_ignore_ascii_case(name)).flat_map(|it| it.1.iter().cloned());
    let bytes = entry.bin_attrs.iter().filter(|it| it.0.eq_ignore_ascii_case(name)).flat_map(|it| it.1);
    // Bytes can look like a text by chance. And whoever may choose an ID must not be able to
    // write that of somebody else, so a text cannot begin like the digits.
    let is_text = |it: &str| it.bytes().all(|it| it.is_ascii_graphic()) && !it.starts_with("0x");
    let texts = texts.map(|it| if is_text(&it) { it } else { hexadecimal(it.as_bytes()) });
    let mut all = texts.chain(bytes.map(|it| hexadecimal(it)));
    let first = all.next().filter(|it| !["", "0x"].contains(&&**it))?;
    all.next().is_none().then_some(first)
}

fn hexadecimal(bytes: &[u8]) -> String {
    let digits: String = bytes.iter().map(|it| format!("{it:02x}")).collect();
    format!("0x{digits}")
}

async fn search(
    line: &mut Line,
    base: &str,
    filter: &str,
    attributes: &[&str],
    most: i32,
) -> Result<Vec<SearchEntry>, DirectoryError> {
    let options = SearchOptions::new().sizelimit(most);
    let result = line.ldap.with_search_options(options).search(base, Scope::Subtree, filter, attributes).await;
    let ldap3::SearchResult(entries, answer) = result.map_err(unreachable)?;
    let entries = entries.into_iter().filter(|it| !it.is_ref() && !it.is_intermediate());
    let entries: Vec<_> = entries.map(SearchEntry::construct).collect();
    match answer.rc {
        0 => Ok(entries),
        // There are more. For a person, two are too many already.
        4 if entries.len() > 1 && most == 2 => Ok(entries),
        code => Err(DirectoryError::Refused(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_is_let_in() {
        let answer = |rc| LdapResult { rc, matched: String::new(), text: String::new(), refs: vec![], ctrls: vec![] };
        assert_eq!(is_password(answer(0)), Ok(true));
        for code in [49, 32, 48, 19, 53] {
            assert_eq!(is_password(answer(code)), Ok(false), "{code}");
        }
        // Busy, away, an error of its own, encryption that it wants, another server.
        for code in [51, 52, 80, 13, 10] {
            assert_eq!(is_password(answer(code)), Err(DirectoryError::Refused(code)));
        }
    }

    #[test]
    fn ids() {
        let entry = |texts: &[&str], bytes: &[&[u8]]| SearchEntry {
            dn: "cn=a".to_string(),
            attrs: HashMap::from([("objectguid".to_string(), texts.iter().map(|it| it.to_string()).collect())]),
            bin_attrs: HashMap::from([("objectGUID".to_string(), bytes.iter().map(|it| it.to_vec()).collect())]),
        };
        let id = |texts: &[&str], bytes: &[&[u8]]| id_of(&entry(texts, bytes), "objectGUID");
        assert_eq!(id(&["6d-1f"], &[]).unwrap(), "6d-1f");
        assert_eq!(id(&[], &[&[0xff, 0x01]]).unwrap(), "0xff01");
        assert_eq!(id(&["a\n"], &[]).unwrap(), "0x610a");
        assert_eq!(id(&["610a"], &[]).unwrap(), "610a");
        assert_eq!(id(&["0x610a"], &[]).unwrap(), "0x307836313061");
        for none in [&[][..], &["a", "b"], &[""]] {
            assert_eq!(id(none, &[]), None);
        }
        assert_eq!(id(&["a"], &[&[0xff]]), None);
        assert_eq!(id(&[], &[&[]]), None);
    }
}
