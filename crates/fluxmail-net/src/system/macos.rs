//! macOS: what `scutil --proxy` prints, the settings of the network service
//! in use.

use std::collections::HashMap;

use super::exceptions::Exceptions;
use super::url::parse_address;
use super::{ProxyTraffic, Settings};
use crate::bypass::Bypass;
use crate::proxy::ProxyKind;

#[cfg(target_os = "macos")]
pub(super) fn read() -> super::Reading {
    use super::command::{Failure, LIMIT, run};

    let text = run("/usr/sbin/scutil", &["--proxy"], LIMIT).map_err(|failure| match failure {
        Failure::Missing => "scutil is missing".to_owned(),
        Failure::Refused => "scutil failed".to_owned(),
        Failure::Broken(why) => why,
    })?;
    Ok(Some(parse(&text)?))
}

/// The names of one proxy's keys: whether it is on, where it is, and its
/// port, with the default one.
const PROXIES: [(ProxyTraffic, ProxyKind, [&str; 3], u16); 3] = [
    (
        ProxyTraffic::Socks,
        ProxyKind::Socks5,
        ["SOCKSEnable", "SOCKSProxy", "SOCKSPort"],
        1080,
    ),
    (
        ProxyTraffic::Https,
        ProxyKind::HttpConnect,
        ["HTTPSEnable", "HTTPSProxy", "HTTPSPort"],
        443,
    ),
    (
        ProxyTraffic::Http,
        ProxyKind::HttpConnect,
        ["HTTPEnable", "HTTPProxy", "HTTPPort"],
        80,
    ),
];

/// A dictionary of `Key : value` lines. Nested ones other than the
/// exceptions (`__SCOPED__`, the settings per interface) are passed over.
pub(super) fn parse(text: &str) -> Result<Settings, &'static str> {
    let mut lines = text.lines().map(str::trim);
    match lines.find(|line| !line.is_empty()) {
        Some("<dictionary> {") => {}
        Some("No proxy configuration available") => return Ok(Settings::default()),
        _ => return Err("scutil printed no dictionary"),
    }
    let mut depth = 1_u32;
    let mut values = HashMap::new();
    let mut in_exceptions = false;
    let mut listed = Vec::new();
    for line in lines {
        if line == "}" {
            depth = depth.saturating_sub(1);
            in_exceptions = false;
            continue;
        }
        let Some((name, value)) = line.split_once(" : ") else {
            continue;
        };
        if value.ends_with('{') {
            depth += 1;
            in_exceptions = depth == 2 && name == "ExceptionsList";
        } else if depth == 1 {
            values.insert(name, value);
        } else if in_exceptions {
            listed.push(value);
        }
    }
    if depth != 0 {
        return Err("scutil printed half a dictionary");
    }

    let on = |name: &str| values.get(name) == Some(&"1");
    let mut proxies = Vec::new();
    for (traffic, kind, [enable, host, port], default_port) in PROXIES {
        let Some(host) = values.get(host).filter(|_| on(enable)) else {
            continue;
        };
        let port = match values.get(port) {
            Some(port) => port.parse().map_err(|_| "a proxy's port is not a port")?,
            None => default_port,
        };
        proxies.push((traffic, parse_address(host, kind, port)?));
    }
    let mut exceptions = Exceptions::read(listed, false);
    if on("ExcludeSimpleHostnames") {
        exceptions.rules.push(Bypass::Local);
    }
    Ok(Settings {
        proxies,
        exceptions,
        script: on("ProxyAutoConfigEnable"),
        detection: on("ProxyAutoDiscoveryEnable"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Mac without a proxy, as printed by macOS 27.
    const NONE: &str = "<dictionary> {
  FTPPassive : 1
  HTTPEnable : 0
  HTTPSEnable : 0
  ProxyAutoConfigEnable : 0
  SOCKSEnable : 0
}
";

    const ALL: &str = "<dictionary> {
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
    2 : 192.168.0.0/16
    3 : localhost
  }
  ExcludeSimpleHostnames : 1
  FTPPassive : 1
  HTTPEnable : 1
  HTTPPort : 6152
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 6152
  HTTPSProxy : 127.0.0.1
  ProxyAutoConfigEnable : 1
  ProxyAutoConfigURLString : http://wpad.example/proxy.pac
  SOCKSEnable : 1
  SOCKSPort : 6153
  SOCKSProxy : 127.0.0.1
  __SCOPED__ : <dictionary> {
    en0 : <dictionary> {
      ExceptionsList : <array> {
        0 : scoped.test
      }
      SOCKSEnable : 1
      SOCKSPort : 1
      SOCKSProxy : scoped.test
    }
  }
}
";

    #[test]
    fn nothing_switched_on_is_no_proxy() {
        assert_eq!(parse(NONE).unwrap(), Settings::default());
        assert_eq!(
            parse("No proxy configuration available\n").unwrap(),
            Settings::default()
        );
    }

    #[test]
    fn socks_comes_first_and_the_exceptions_are_read() {
        let settings = parse(ALL).unwrap();
        let proxies: Vec<_> = settings
            .proxies
            .iter()
            .map(|(traffic, proxy)| (*traffic, proxy.kind, proxy.host.as_str(), proxy.port))
            .collect();
        assert_eq!(
            proxies,
            [
                (ProxyTraffic::Socks, ProxyKind::Socks5, "127.0.0.1", 6153),
                (
                    ProxyTraffic::Https,
                    ProxyKind::HttpConnect,
                    "127.0.0.1",
                    6152
                ),
                (
                    ProxyTraffic::Http,
                    ProxyKind::HttpConnect,
                    "127.0.0.1",
                    6152
                ),
            ]
        );
        assert_eq!(
            settings.exceptions.listed,
            ["*.local", "169.254/16", "192.168.0.0/16", "localhost"]
        );
        let skips = |host: &str| {
            settings
                .exceptions
                .rules
                .iter()
                .any(|rule| rule.matches(host))
        };
        for host in ["nas.local", "169.254.1.1", "192.168.1.2", "intranet"] {
            assert!(skips(host), "{host}");
        }
        assert!(!skips("scoped.test"));
        assert!(!skips("imap.example.com"));
        assert!(settings.script);
        assert!(!settings.detection);
    }

    #[test]
    fn a_proxy_that_is_switched_off_keeps_its_address_unused() {
        let text = "<dictionary> {
  HTTPEnable : 0
  HTTPPort : 6152
  HTTPProxy : 127.0.0.1
  ProxyAutoDiscoveryEnable : 1
}";
        let settings = parse(text).unwrap();
        assert!(settings.proxies.is_empty());
        assert!(settings.detection && !settings.script);
    }

    #[test]
    fn other_output_is_an_error() {
        for bad in [
            "",
            "usage: scutil",
            "<dictionary> {\n  HTTPEnable : 1",
            "<dictionary> {\n  HTTPEnable : 1\n  HTTPProxy : a.test\n  HTTPPort : x\n}",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
