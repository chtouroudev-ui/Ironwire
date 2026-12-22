//! Where to listen, and who may ask.

use ironwire_web::settings::{invalid, optional};
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};

/// A token shorter than this could be guessed.
const SHORTEST: usize = 32;

/// The settings. `default()` has the defaults below, and `from_env()` changes those whose
/// variable is set.
#[derive(Clone)]
pub struct ManageConfig {
    /// `MANAGEMENT_ADDRESS`: where to listen. 127.0.0.1:8090.
    pub address: SocketAddr,
    /// `MANAGEMENT_TOKEN`: what a request has to send as `Authorization: Bearer ...`. At
    /// least 32 characters, such as from `openssl rand -hex 32`. None, which is only
    /// allowed with an address of this machine.
    pub token: Option<String>,
}

impl fmt::Debug for ManageConfig {
    /// Without the token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let token = self.token.as_ref().map(|_| "...");
        f.debug_struct("ManageConfig").field("address", &self.address).field("token", &token).finish()
    }
}

impl Default for ManageConfig {
    fn default() -> ManageConfig {
        ManageConfig { address: (Ipv4Addr::LOCALHOST, 8090).into(), token: None }
    }
}

impl ManageConfig {
    pub fn from_env() -> io::Result<ManageConfig> {
        ManageConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<ManageConfig> {
        let default = ManageConfig::default();
        let address = optional(&variable, "MANAGEMENT_ADDRESS")?.unwrap_or(default.address);
        let config = ManageConfig { address, token: optional(&variable, "MANAGEMENT_TOKEN")? };
        config.check()?;
        Ok(config)
    }

    pub(crate) fn check(&self) -> io::Result<()> {
        let is_visible = |it: &u8| it.is_ascii_graphic();
        match &self.token {
            None if !self.address.ip().to_canonical().is_loopback() => {
                Err(invalid("MANAGEMENT_ADDRESS can be reached by others, so MANAGEMENT_TOKEN has to be set"))
            }
            Some(token) if token.len() < SHORTEST => {
                Err(invalid(format!("MANAGEMENT_TOKEN has to have at least {SHORTEST} characters")))
            }
            Some(token) if !token.as_bytes().iter().all(is_visible) => {
                Err(invalid("MANAGEMENT_TOKEN can only have letters, digits and signs of ASCII"))
            }
            _ => Ok(()),
        }
    }
}
