//! Windows: the signed-in user's Internet settings in the registry, which
//! the Settings app and Internet Options write.

use super::exceptions::Exceptions;
use super::url::parse_address;
use super::{ProxyTraffic, Settings};
use crate::proxy::{Proxy, ProxyKind};

/// The values as the registry has them.
#[derive(Default)]
pub(super) struct Values {
    /// `ProxyEnable`.
    enabled: bool,
    /// `ProxyServer`: `host:port` for everything, or
    /// `http=host:port;https=host:port;socks=host:port`.
    server: String,
    /// `ProxyOverride`, separated by semicolons.
    exceptions: String,
    /// `AutoConfigURL`.
    script: String,
    /// `Connections\DefaultConnectionSettings`: a version, a counter and a
    /// set of flags, four bytes each, then what is above once more.
    connection: Vec<u8>,
}

/// The flag of `DefaultConnectionSettings` for "Automatically detect
/// settings".
const DETECTS: u8 = 0x08;

#[cfg(target_os = "windows")]
pub(super) fn read() -> super::Reading {
    let values = values().map_err(|error| format!("the registry: {}", error.code()))?;
    Ok(Some(parse(&values)?))
}

#[cfg(target_os = "windows")]
fn values() -> windows_registry::Result<Values> {
    use windows_registry::{CURRENT_USER, Result};

    const PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    /// `None` for a key or value that is not there.
    fn optional<T>(read: Result<T>) -> Result<Option<T>> {
        /// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`.
        const NOT_FOUND: i32 = -2_147_024_894;
        match read {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.code().0 == NOT_FOUND => Ok(None),
            Err(error) => Err(error),
        }
    }

    let Some(key) = optional(CURRENT_USER.open(PATH))? else {
        return Ok(Values::default());
    };
    let text = |name: &str| optional(key.get_string(name)).map(Option::unwrap_or_default);
    let connection = optional(
        key.open("Connections")
            .and_then(|connections| connections.get_value("DefaultConnectionSettings")),
    )?;
    Ok(Values {
        enabled: optional(key.get_u32("ProxyEnable"))?.is_some_and(|enabled| enabled != 0),
        server: text("ProxyServer")?,
        exceptions: text("ProxyOverride")?,
        script: text("AutoConfigURL")?,
        connection: connection.map(|value| value.to_vec()).unwrap_or_default(),
    })
}

pub(super) fn parse(values: &Values) -> Result<Settings, &'static str> {
    let separators = [';', ' ', '\t', '\r', '\n'];
    let mut settings = Settings {
        script: !values.script.trim().is_empty(),
        detection: values
            .connection
            .get(8)
            .is_some_and(|flags| flags & DETECTS != 0),
        ..Settings::default()
    };
    if !values.enabled {
        return Ok(settings);
    }
    for entry in values.server.split(separators) {
        if let Some(named) = proxy(entry)? {
            settings.proxies.push(named);
        }
    }
    settings.proxies.sort_by_key(|(traffic, _)| *traffic);
    settings.exceptions = Exceptions::read(
        values
            .exceptions
            .split(separators)
            // Asks for loopback to go through the proxy, which never does.
            .filter(|entry| !entry.eq_ignore_ascii_case("<-loopback>")),
        false,
    );
    Ok(settings)
}

/// One entry of `ProxyServer`; `None` for a protocol mail has no use for.
fn proxy(entry: &str) -> Result<Option<(ProxyTraffic, Proxy)>, &'static str> {
    let (traffic, kind, address, port) = match entry.split_once('=') {
        None => (ProxyTraffic::All, ProxyKind::HttpConnect, entry, 80),
        Some((protocol, address)) => match protocol.to_ascii_lowercase().as_str() {
            // Windows itself speaks version 4 to a proxy without a scheme.
            "socks" => (ProxyTraffic::Socks, ProxyKind::Socks4, address, 1080),
            "https" => (ProxyTraffic::Https, ProxyKind::HttpConnect, address, 80),
            "http" => (ProxyTraffic::Http, ProxyKind::HttpConnect, address, 80),
            _ => return Ok(None),
        },
    };
    if address.is_empty() {
        return Ok(None);
    }
    Ok(Some((traffic, parse_address(address, kind, port)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DefaultConnectionSettings` up to the flags.
    fn connection(flags: u8) -> Vec<u8> {
        vec![0x46, 0, 0, 0, 0x1b, 0, 0, 0, flags, 0, 0, 0, 0, 0, 0, 0]
    }

    fn read(server: &str, exceptions: &str) -> Settings {
        parse(&Values {
            enabled: true,
            server: server.to_owned(),
            exceptions: exceptions.to_owned(),
            connection: connection(0x03),
            ..Values::default()
        })
        .unwrap()
    }

    fn named(settings: &Settings) -> Vec<(ProxyTraffic, ProxyKind, &str, u16)> {
        settings
            .proxies
            .iter()
            .map(|(traffic, proxy)| (*traffic, proxy.kind, proxy.host.as_str(), proxy.port))
            .collect()
    }

    #[test]
    fn one_server_is_for_everything() {
        let settings = read(
            "127.0.0.1:7890",
            "localhost;127.*;10.*;172.16.*;192.168.*;*.corp.example;<local>",
        );
        assert_eq!(
            named(&settings),
            [(ProxyTraffic::All, ProxyKind::HttpConnect, "127.0.0.1", 7890)]
        );
        let skips = |host: &str| {
            settings
                .exceptions
                .rules
                .iter()
                .any(|rule| rule.matches(host))
        };
        for host in ["10.2.3.4", "192.168.0.9", "a.corp.example", "intranet"] {
            assert!(skips(host), "{host}");
        }
        for host in ["corp.example", "11.2.3.4", "imap.example.com"] {
            assert!(!skips(host), "{host}");
        }
        assert!(!settings.script && !settings.detection);
    }

    #[test]
    fn a_server_per_protocol_prefers_socks() {
        let settings = read(
            "http=web.example:8080;https=ada:pw@web.example:8443;ftp=f.example:21;socks=s.example",
            "<-loopback>",
        );
        assert_eq!(
            named(&settings),
            [
                (ProxyTraffic::Socks, ProxyKind::Socks4, "s.example", 1080),
                (
                    ProxyTraffic::Https,
                    ProxyKind::HttpConnect,
                    "web.example",
                    8443
                ),
                (
                    ProxyTraffic::Http,
                    ProxyKind::HttpConnect,
                    "web.example",
                    8080
                ),
            ]
        );
        assert_eq!(settings.exceptions, Exceptions::default());
        assert_eq!(
            named(&read("socks=socks5://s.example:1081", "")),
            [(ProxyTraffic::Socks, ProxyKind::Socks5, "s.example", 1081)]
        );
    }

    #[test]
    fn a_switched_off_server_is_not_used_and_a_script_is_told() {
        let off = parse(&Values {
            server: "127.0.0.1:7890".to_owned(),
            script: "http://wpad.example/proxy.pac".to_owned(),
            connection: connection(0x0d),
            ..Values::default()
        })
        .unwrap();
        assert!(off.proxies.is_empty());
        assert!(off.script && off.detection);
        assert_eq!(parse(&Values::default()).unwrap(), Settings::default());
    }

    #[test]
    fn a_server_that_cannot_be_read_is_an_error() {
        let values = Values {
            enabled: true,
            server: "127.0.0.1:port".to_owned(),
            ..Values::default()
        };
        assert!(parse(&values).is_err());
    }
}
