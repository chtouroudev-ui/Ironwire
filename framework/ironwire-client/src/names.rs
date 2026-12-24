//! What services are called in metrics.

use crate::Inner;
use ironwire_web::measure::{self, Reading, Source};
use std::borrow::Cow;
use std::sync::{Mutex, PoisonError};

/// How many have a name. The others are together.
const MOST: usize = 20;
const OTHERS: &str = "_OTHER";

/// The first services of a client. An address that is a number is one of the others: an application
/// can call any that it is told.
#[derive(Default)]
pub(crate) struct Names(Mutex<Vec<String>>);

impl Names {
    /// `service` is as `origin` makes it: `https://stock:8443`.
    pub fn of(&self, service: &str) -> Cow<'static, str> {
        let name = service.split_once("://").map_or(service, |it| it.1);
        let host = name.rsplit_once(':').map_or(name, |it| it.0);
        if name.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok() {
            return OTHERS.into();
        }
        let mut names = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !names.iter().any(|it| it == name) {
            if names.len() >= MOST {
                return OTHERS.into();
            }
            names.push(name.to_string());
        }
        name.to_string().into()
    }
}

impl Source for Inner {
    fn read(&self, readings: &mut Vec<Reading>) {
        for service in self.breakers.open() {
            let labels = vec![("server.address", self.names.of(&service))];
            readings.push(Reading { metric: &measure::CLIENT_OPEN, labels, value: 1.0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Names;

    #[test]
    fn there_are_not_too_many() {
        let names = Names::default();
        assert_eq!(names.of("https://stock:8443"), "stock:8443");
        assert_eq!(names.of("http://192.0.2.7:80"), "_OTHER");
        assert_eq!(names.of("http://[2001:db8::1]:80"), "_OTHER");
        for number in 0..100 {
            names.of(&format!("http://of-customer-{number}:80"));
        }
        assert_eq!(names.of("http://of-customer-99:80"), "_OTHER");
        assert_eq!(names.of("https://stock:8443"), "stock:8443");
    }
}
