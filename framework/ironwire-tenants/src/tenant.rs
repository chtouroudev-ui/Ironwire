//! Whose data it is.

use crate::access::Current;
use ironwire_web::{AppError, Request};
use std::fmt::{self, Display, Write};
use std::sync::Arc;

/// The longest name, in bytes. As a folder it can take three times as much, and a disk takes 255.
const LONGEST: usize = 80;

/// A customer of the application: an organization, a shop, a school.
///
/// As an argument of a handler, it is that of the user who is signed in, by [`Tenants`](crate::Tenants) in the state: 401
/// if nobody is, and 403 if the user belongs to none. Where there is no user, such as in a job, [`known`](Tenant::known)
/// makes one.
///
/// It cannot be read from JSON or a form, so that no client can say which one it is.
///
/// ```compile_fail,E0277
/// #[derive(serde::Deserialize)]
/// struct Order {
///     tenant: ironwire_tenants::Tenant,
/// }
/// ```
///
/// It is good as a part of the key of a cache in memory: `Cache<(Tenant, u64), Order>`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tenant(Arc<str>);

impl fmt::Debug for Tenant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Tenant").field(&self.name()).finish()
    }
}

impl Tenant {
    /// A customer that the application itself knows: from a table of its own, or from what it has written before.
    ///
    /// **Never from what a client has sent**, such as a header, a host name or a part of the path: anybody can write there
    /// the name of another. A 500 if it is empty, longer than 80 bytes, or has control characters.
    pub fn known(name: &str) -> Result<Tenant, AppError> {
        Tenant::read(name).ok_or_else(|| AppError::internal("this cannot be the name of a customer"))
    }

    pub(crate) fn read(name: &str) -> Option<Tenant> {
        let is_good = !name.is_empty() && name.len() <= LONGEST && !name.chars().any(char::is_control);
        is_good.then(|| Tenant(name.into()))
    }

    /// The customer of a request that [`Tenants::require`](crate::Tenants::require) has let pass, for other middleware.
    pub fn of(request: &Request) -> Option<&Tenant> {
        request.extensions().get::<Current>().map(|it| &it.tenant)
    }

    /// The customer and the user of a request that [`Tenants::require`](crate::Tenants::require) has let pass, as one text
    /// that is the same for no other two. For what belongs to a user who can have several customers, such as the keys of
    /// `ironwire-idempotency`: `Idempotency::new(&db, Tenant::with_user)`.
    pub fn with_user(request: &Request) -> Option<String> {
        let Current { tenant, user } = request.extensions().get::<Current>()?;
        // With its length, the issuer ends where it does.
        Some(tenant.key(format_args!("{}:{}:{}", user.issuer().len(), user.issuer(), user.subject())))
    }

    /// The name, as the token or the application has it. For a key of something, take [`key`](Tenant::key).
    pub fn name(&self) -> &str {
        &self.0
    }

    /// The name with nothing but lower-case letters, digits, `-` and `_`: for a folder, or for a part of a subject. Two
    /// customers never have the same, also on a disk that does not tell `A` from `a`. `acme-7` stays as it is, and `Acme`
    /// is `_41cme`.
    ///
    /// Put them all in a folder of their own, so that a customer called `public` does not get what is in yours:
    /// `files.folder("tenants").folder(&tenant.folder())`.
    pub fn folder(&self) -> String {
        let mut folder = String::with_capacity(self.0.len());
        for it in self.0.bytes() {
            match it {
                b'a'..=b'z' | b'0'..=b'9' | b'-' => folder.push(it.into()),
                _ => write!(folder, "_{it:02x}").expect("a String takes all"),
            }
        }
        folder
    }

    /// A key for this customer only: `tenant.key(7)` is `tenant:acme:7`. For Redis, a lock, a `SharedCache`, a limit, or a channel of
    /// a feed. No key of another customer is the same, whatever `rest` is, and no key of a module of the framework.
    pub fn key(&self, rest: impl Display) -> String {
        // There is no `:` in the name. The word keeps a customer called `cache` out of the keys of `SharedCache`.
        format!("tenant:{}:{rest}", self.folder())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn names() {
        let long = "x".repeat(LONGEST);
        for good in ["acme", "Acme GmbH", "org_01H", "a:b", "../x", "é", &*long] {
            assert_eq!(Tenant::known(good).unwrap().name(), good);
        }
        for bad in ["", "a\nb", "a\0", "\u{85}", &format!("{long}x")] {
            assert!(Tenant::known(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn no_two_are_the_same() {
        let names = ["a", "A", "_41", "_", "_5f", "a:b", "a_3ab", "é", "a b", "..", "a/b", "a.b", "-"];
        let folders: HashSet<String> = names.iter().map(|it| Tenant::known(it).unwrap().folder()).collect();
        assert_eq!(folders.len(), names.len());
        for it in folders {
            assert!(it.bytes().all(|it| it.is_ascii_lowercase() || it.is_ascii_digit() || b"-_".contains(&it)), "{it}");
        }
        let [a, b] = ["a", "a:b"].map(|it| Tenant::known(it).unwrap());
        assert_ne!(a.key("b:c"), b.key("c"));
        assert_eq!(a.key(7), "tenant:a:7");
        // The longest name still fits on a disk.
        assert!(Tenant::known(&"X".repeat(LONGEST)).unwrap().folder().len() <= 255);
    }
}
