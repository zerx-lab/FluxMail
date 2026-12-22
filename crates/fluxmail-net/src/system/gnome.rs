//! Linux: GNOME's proxy settings, which other desktops built on GSettings
//! share, as `gsettings` prints them.

use std::collections::HashMap;

use super::exceptions::Exceptions;
use super::url::parse_address;
use super::{ProxyTraffic, Settings};
use crate::proxy::{ProxyCredentials, ProxyKind};

#[cfg(target_os = "linux")]
pub(super) fn read() -> super::Reading {
    use super::command::{Failure, LIMIT, run};

    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if !uses_gsettings(&desktop) {
        return Ok(None);
    }
    match run(
        "gsettings",
        &["list-recursively", "org.gnome.system.proxy"],
        LIMIT,
    ) {
        Ok(text) => Ok(Some(parse(&text)?)),
        // Not installed, or without GNOME's schemas.
        Err(Failure::Missing | Failure::Refused) => Ok(None),
        Err(Failure::Broken(why)) => Err(why),
    }
}

/// Whether the desktop's proxy is the one in GSettings. KDE keeps its own,
/// and GNOME's settings then say "none" whatever the person set.
fn uses_gsettings(desktop: &str) -> bool {
    !desktop
        .split(':')
        .any(|name| name.eq_ignore_ascii_case("KDE"))
}

/// Lines of `schema key value`, the value written as a GVariant.
pub(super) fn parse(text: &str) -> Result<Settings, &'static str> {
    const ROOT: &str = "org.gnome.system.proxy";
    let values: HashMap<(&str, &str), &str> = text
        .lines()
        .filter_map(|line| {
            let (schema, rest) = line.trim().split_once(' ')?;
            let (key, value) = rest.split_once(' ')?;
            let schema = schema.strip_prefix(ROOT)?;
            Some(((schema.trim_start_matches('.'), key), value.trim()))
        })
        .collect();
    let string = |schema: &str, key: &str| {
        values
            .get(&(schema, key))
            .and_then(|value| strings(value).into_iter().next())
            .unwrap_or_default()
    };

    let mode = string("", "mode");
    match mode.as_str() {
        "none" => return Ok(Settings::default()),
        "auto" => {
            // Without an address the script is looked for on the network.
            let script = !string("", "autoconfig-url").is_empty();
            return Ok(Settings {
                script,
                detection: !script,
                ..Settings::default()
            });
        }
        "manual" => {}
        _ => return Err("gsettings printed no proxy mode"),
    }

    let mut proxies = Vec::new();
    for (traffic, schema, kind) in [
        (ProxyTraffic::Socks, "socks", ProxyKind::Socks5),
        (ProxyTraffic::Https, "https", ProxyKind::HttpConnect),
        (ProxyTraffic::Http, "http", ProxyKind::HttpConnect),
    ] {
        let host = string(schema, "host");
        let port = values
            .get(&(schema, "port"))
            .and_then(|port| port.parse().ok())
            .unwrap_or(0);
        // Port 0 is how an unset proxy is stored.
        if host.is_empty() || port == 0 {
            continue;
        }
        let mut proxy = parse_address(&host, kind, port)?;
        if values.get(&(schema, "use-authentication")) == Some(&"true") {
            proxy.credentials = Some(ProxyCredentials {
                username: string(schema, "authentication-user"),
                password: string(schema, "authentication-password"),
            });
        }
        proxies.push((traffic, proxy));
    }
    let listed = values
        .get(&("", "ignore-hosts"))
        .map(|value| strings(value))
        .unwrap_or_default();
    // GLib reads `example.com`, `.example.com` and `*.example.com` alike:
    // the domain and everything under it.
    let names = listed.iter().map(|entry| {
        entry
            .strip_prefix("*.")
            .or_else(|| entry.strip_prefix('.'))
            .unwrap_or(entry)
    });
    let rules = Exceptions::read(names, true).rules;
    Ok(Settings {
        proxies,
        exceptions: Exceptions { listed, rules },
        script: false,
        detection: false,
    })
}

/// The quoted strings of a GVariant: one, or those of an array.
fn strings(value: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = value.chars();
    while let Some(quote) = rest.find(|c| matches!(c, '\'' | '"')) {
        let mut string = String::new();
        while let Some(c) = rest.next() {
            match c {
                '\\' => string.extend(rest.next()),
                c if c == quote => break,
                c => string.push(c),
            }
        }
        found.push(string);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GNOME's defaults with `changes` in place of the lines they name.
    fn output(changes: &[(&str, &str)]) -> String {
        const DEFAULTS: [(&str, &str); 17] = [
            ("proxy autoconfig-url", "''"),
            ("proxy ignore-hosts", "['localhost', '127.0.0.0/8', '::1']"),
            ("proxy mode", "'none'"),
            ("proxy use-same-proxy", "true"),
            ("proxy.ftp host", "''"),
            ("proxy.ftp port", "0"),
            ("proxy.http authentication-password", "''"),
            ("proxy.http authentication-user", "''"),
            ("proxy.http enabled", "false"),
            ("proxy.http host", "''"),
            ("proxy.http port", "8080"),
            ("proxy.http use-authentication", "false"),
            ("proxy.https host", "''"),
            ("proxy.https port", "0"),
            ("proxy.socks host", "''"),
            ("proxy.socks port", "0"),
            ("proxy.socks unknown", "@as []"),
        ];
        DEFAULTS
            .iter()
            .map(|(name, value)| {
                let value = changes
                    .iter()
                    .find(|(changed, _)| changed == name)
                    .map_or(*value, |(_, value)| *value);
                format!("org.gnome.system.{name} {value}\n")
            })
            .collect()
    }

    #[test]
    fn no_mode_is_no_proxy() {
        assert_eq!(parse(&output(&[])).unwrap(), Settings::default());
        // The address stays when the proxy is switched off.
        let off = output(&[("proxy.http host", "'127.0.0.1'")]);
        assert!(parse(&off).unwrap().proxies.is_empty());
    }

    #[test]
    fn manual_proxies_are_read_with_login_and_exceptions() {
        let settings = parse(&output(&[
            ("proxy mode", "'manual'"),
            (
                "proxy ignore-hosts",
                "['localhost', '*.corp.example', '10.0.0.0/8', \"it's\"]",
            ),
            ("proxy.http host", "'web.example'"),
            ("proxy.http use-authentication", "true"),
            ("proxy.http authentication-user", "'ada'"),
            ("proxy.http authentication-password", r"'p\'w'"),
            ("proxy.socks host", "'127.0.0.1'"),
            ("proxy.socks port", "7891"),
        ]))
        .unwrap();
        let [(ProxyTraffic::Socks, socks), (ProxyTraffic::Http, http)] =
            settings.proxies.as_slice()
        else {
            panic!("unexpected {settings:?}");
        };
        assert_eq!(
            (socks.kind, socks.host.as_str(), socks.port),
            (ProxyKind::Socks5, "127.0.0.1", 7891)
        );
        assert_eq!((http.host.as_str(), http.port), ("web.example", 8080));
        assert_eq!(http.credentials.as_ref().unwrap().password, "p'w");
        assert_eq!(
            settings.exceptions.listed,
            ["localhost", "*.corp.example", "10.0.0.0/8", "it's"]
        );
        let skips = |host: &str| {
            settings
                .exceptions
                .rules
                .iter()
                .any(|rule| rule.matches(host))
        };
        for host in ["corp.example", "a.corp.example", "10.1.1.1"] {
            assert!(skips(host), "{host}");
        }
        assert!(!skips("example"));
    }

    #[test]
    fn automatic_mode_is_a_script_or_a_search_for_one() {
        let script = parse(&output(&[
            ("proxy mode", "'auto'"),
            ("proxy autoconfig-url", "'http://wpad.example/proxy.pac'"),
            ("proxy.http host", "'left.over'"),
        ]))
        .unwrap();
        assert!(script.script && !script.detection && script.proxies.is_empty());
        let search = parse(&output(&[("proxy mode", "'auto'")])).unwrap();
        assert!(search.detection && !search.script);
    }

    #[test]
    fn other_output_is_an_error() {
        assert!(parse("").is_err());
        assert!(parse("No such schema").is_err());
    }

    #[test]
    fn kde_keeps_its_proxy_elsewhere() {
        assert!(uses_gsettings("ubuntu:GNOME"));
        assert!(uses_gsettings(""));
        assert!(!uses_gsettings("KDE"));
    }
}
