//! The proxy the system names. The environment comes first (`ALL_PROXY`,
//! `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY`); without a proxy there, the
//! operating system's own settings count: System Settings on macOS, the
//! signed-in user's Internet settings on Windows, GNOME's on Linux. Phones
//! have only the environment.
//!
//! Automatic configuration scripts (PAC) are not run. Whether the system
//! has one is reported, so that nobody takes it to be followed.

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod command;
mod environment;
mod exceptions;
#[cfg(any(test, target_os = "linux"))]
mod gnome;
#[cfg(any(test, target_os = "macos"))]
mod macos;
mod url;
#[cfg(any(test, target_os = "windows"))]
mod windows;

use std::sync::{Arc, Mutex, PoisonError};

use rustls::pki_types::UnixTime;

use crate::bypass::{self, Bypass};
use crate::proxy::Proxy;
use exceptions::Exceptions;

pub(crate) use environment::Environment;

/// How long the operating system's settings are used before they are read
/// again. Reading them may start a process, which is too much for each of
/// the connections a sync opens at once.
const KEEP_SECONDS: u64 = 5;

/// The traffic a proxy is named for, in the order mail prefers them: it is
/// neither HTTP nor HTTPS, so a proxy for everything comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProxyTraffic {
    /// Everything.
    All,
    /// Whatever can use a SOCKS proxy.
    Socks,
    /// HTTPS.
    Https,
    /// HTTP.
    Http,
}

/// Where the system's proxy was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SystemProxySource {
    /// The environment variables.
    Environment,
    /// The operating system's settings.
    Settings,
    /// Nowhere: connections are direct.
    None,
}

/// Why the system's proxy cannot be told or used.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SystemProxyProblem {
    /// This platform's settings cannot be read. Connections are direct.
    Unsupported,
    /// Reading the settings failed. Connections are direct meanwhile.
    Unreadable,
    /// This environment variable names no usable proxy. Connections fail.
    UnusableVariable(&'static str),
}

/// What [`ProxyChoice::System`](crate::ProxyChoice::System) follows now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemProxy {
    pub source: SystemProxySource,
    /// The proxies named, the one connections use first.
    pub proxies: Vec<(ProxyTraffic, Proxy)>,
    /// The destinations that skip them, as the system writes them.
    pub exceptions: Vec<String>,
    /// The system has an automatic configuration script, which is not run.
    pub script_ignored: bool,
    /// The system looks for such a script on the network by itself, which
    /// is not done here.
    pub detection_ignored: bool,
    pub problem: Option<SystemProxyProblem>,
}

/// The operating system's settings.
#[derive(Clone, Default, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(crate) struct Settings {
    /// In the order of [`ProxyTraffic`].
    proxies: Vec<(ProxyTraffic, Proxy)>,
    exceptions: Exceptions,
    script: bool,
    detection: bool,
}

/// `None` where the settings cannot be read on this platform; the error is
/// why reading them failed, without anything that was read.
pub(crate) type Reading = Result<Option<Settings>, String>;

type SettingsReader = Box<dyn Fn() -> Reading + Send + Sync>;

struct Kept {
    read_at: u64,
    reading: Arc<Reading>,
}

/// Reads the system's proxy, keeping the operating system's part a moment.
pub(crate) struct System {
    environment: Environment,
    settings: SettingsReader,
    /// Seconds since the Unix epoch.
    clock: fn() -> u64,
    /// Held while reading, so that connections opened together read once.
    kept: Mutex<Option<Kept>>,
}

impl System {
    /// The system this process runs in.
    pub(crate) fn new() -> Self {
        Self::with(environment::process(), Box::new(operating_system), || {
            UnixTime::now().as_secs()
        })
    }

    fn with(environment: Environment, settings: SettingsReader, clock: fn() -> u64) -> Self {
        Self {
            environment,
            settings,
            clock,
            kept: Mutex::new(None),
        }
    }

    /// An environment, and the output of `scutil --proxy` when there is one.
    #[cfg(test)]
    pub(crate) fn scripted(environment: Environment, scutil: Option<&'static str>) -> Self {
        Self::with(
            environment,
            Box::new(move || {
                scutil
                    .map(|text| macos::parse(text).map_err(str::to_owned))
                    .transpose()
            }),
            || 0,
        )
    }

    /// The proxy a connection to `host` goes through. This machine and the
    /// exceptions are reached directly. The error names the environment
    /// variable that names an unusable proxy: carrying on without it would
    /// send traffic the person meant to route elsewhere straight out.
    pub(crate) fn route(&self, host: &str) -> Result<Option<Proxy>, String> {
        let skips = |rules: &[Bypass]| rules.iter().any(|rule| rule.matches(host));
        if bypass::is_loopback(host) {
            return Ok(None);
        }
        let named = environment::read(&self.environment);
        if skips(&named.exceptions.rules) {
            return Ok(None);
        }
        if let Some((variable, why)) = named.unusable {
            return Err(format!("{variable}: {why}"));
        }
        if let Some((_, proxy)) = named.proxies.into_iter().next() {
            return Ok(Some(proxy));
        }
        Ok(match &*self.settings(false) {
            Ok(Some(settings)) if !skips(&settings.exceptions.rules) => {
                settings.proxies.first().map(|(_, proxy)| proxy.clone())
            }
            _ => None,
        })
    }

    /// What connections follow, read anew; connections opened from now on
    /// use what this found.
    pub(crate) fn describe(&self) -> SystemProxy {
        let mut found = SystemProxy {
            source: SystemProxySource::None,
            proxies: Vec::new(),
            exceptions: Vec::new(),
            script_ignored: false,
            detection_ignored: false,
            problem: None,
        };
        let named = environment::read(&self.environment);
        if named.unusable.is_some() || !named.proxies.is_empty() {
            found.source = SystemProxySource::Environment;
            found.proxies = named.proxies;
            found.exceptions = named.exceptions.listed;
            found.problem = named
                .unusable
                .map(|(variable, _)| SystemProxyProblem::UnusableVariable(variable));
            return found;
        }
        match &*self.settings(true) {
            Ok(Some(settings)) => {
                if !settings.proxies.is_empty() {
                    found.source = SystemProxySource::Settings;
                    found.proxies.clone_from(&settings.proxies);
                    found.exceptions = named.exceptions.listed;
                    found
                        .exceptions
                        .extend_from_slice(&settings.exceptions.listed);
                }
                found.script_ignored = settings.script;
                found.detection_ignored = settings.detection;
            }
            Ok(None) => found.problem = Some(SystemProxyProblem::Unsupported),
            Err(_) => found.problem = Some(SystemProxyProblem::Unreadable),
        }
        found
    }

    /// The operating system's settings, at most [`KEEP_SECONDS`] old, or
    /// read now when `anew`.
    fn settings(&self, anew: bool) -> Arc<Reading> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if !anew && let Some(kept) = &*kept {
            let age = (self.clock)().checked_sub(kept.read_at);
            // A clock set back leaves no age to judge by.
            if age.is_some_and(|age| age < KEEP_SECONDS) {
                return Arc::clone(&kept.reading);
            }
        }
        let reading = Arc::new((self.settings)());
        if let Err(why) = &*reading {
            log::warn!("cannot read the system's proxy settings, connecting without them: {why}");
        }
        *kept = Some(Kept {
            read_at: (self.clock)(),
            reading: Arc::clone(&reading),
        });
        reading
    }
}

#[cfg(target_os = "macos")]
fn operating_system() -> Reading {
    macos::read()
}

#[cfg(target_os = "windows")]
fn operating_system() -> Reading {
    windows::read()
}

#[cfg(target_os = "linux")]
fn operating_system() -> Reading {
    gnome::read()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn operating_system() -> Reading {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use super::environment::fixed;
    use super::*;
    use crate::proxy::ProxyKind;

    const MANUAL: &str = "<dictionary> {
  ExceptionsList : <array> {
    0 : *.corp.test
    1 : 10/8
  }
  HTTPEnable : 1
  HTTPPort : 6152
  HTTPProxy : 127.0.0.1
}
";
    const SCRIPT: &str = "<dictionary> {
  ProxyAutoConfigEnable : 1
  ProxyAutoConfigURLString : http://wpad.example/proxy.pac
}
";

    #[test]
    fn the_operating_systems_proxy_is_used_when_the_environment_names_none() {
        let system = System::scripted(fixed(&[("NO_PROXY", "skipped.test")]), Some(MANUAL));
        let proxy = system.route("imap.example.test").unwrap().unwrap();
        assert_eq!(
            (proxy.kind, proxy.host.as_str(), proxy.port),
            (ProxyKind::HttpConnect, "127.0.0.1", 6152)
        );
        for direct in [
            "imap.corp.test",
            "10.1.2.3",
            "skipped.test",
            "localhost",
            "127.0.0.1",
            "[::1]",
        ] {
            assert_eq!(system.route(direct).unwrap(), None, "{direct}");
        }
        let found = system.describe();
        assert_eq!(found.source, SystemProxySource::Settings);
        assert_eq!(found.proxies, [(ProxyTraffic::Http, proxy)]);
        assert_eq!(found.exceptions, ["skipped.test", "*.corp.test", "10/8"]);
        assert_eq!(found.problem, None);
    }

    #[test]
    fn the_environment_comes_before_the_operating_system() {
        let system = System::scripted(
            fixed(&[("ALL_PROXY", "socks5://ada:hunter2@env.test:1080")]),
            Some(MANUAL),
        );
        // The operating system's exceptions belong to its own proxy.
        for host in ["imap.example.test", "imap.corp.test"] {
            assert_eq!(system.route(host).unwrap().unwrap().host, "env.test");
        }
        assert_eq!(system.route("127.0.0.1").unwrap(), None);
        let found = system.describe();
        assert_eq!(found.source, SystemProxySource::Environment);
        assert!(found.exceptions.is_empty());
    }

    #[test]
    fn an_unusable_variable_fails_connections_and_is_named() {
        let system = System::scripted(
            fixed(&[
                ("ALL_PROXY", "ada:hunter2@proxy.test"),
                ("NO_PROXY", "a.test"),
            ]),
            Some(MANUAL),
        );
        let error = system.route("b.test").unwrap_err();
        assert!(error.starts_with("ALL_PROXY: "), "{error}");
        assert!(!error.contains("hunter2") && !error.contains("ada"));
        assert_eq!(system.route("a.test").unwrap(), None);
        let found = system.describe();
        assert_eq!(
            found.problem,
            Some(SystemProxyProblem::UnusableVariable("ALL_PROXY"))
        );
        assert!(found.proxies.is_empty());
    }

    #[test]
    fn a_script_alone_leaves_connections_direct_and_is_reported() {
        let system = System::scripted(fixed(&[]), Some(SCRIPT));
        assert_eq!(system.route("imap.example.test").unwrap(), None);
        let found = system.describe();
        assert_eq!(found.source, SystemProxySource::None);
        assert!(found.script_ignored);
        assert_eq!(found.problem, None);
    }

    #[test]
    fn unreadable_settings_are_not_taken_for_empty_ones() {
        let broken = System::scripted(fixed(&[]), Some("usage: scutil"));
        assert_eq!(broken.route("imap.example.test").unwrap(), None);
        assert_eq!(
            broken.describe().problem,
            Some(SystemProxyProblem::Unreadable)
        );
        let phone = System::scripted(fixed(&[]), None);
        assert_eq!(phone.route("imap.example.test").unwrap(), None);
        assert_eq!(
            phone.describe().problem,
            Some(SystemProxyProblem::Unsupported)
        );
    }

    #[test]
    fn settings_are_kept_a_moment_and_read_anew_on_request() {
        static NOW: AtomicU64 = AtomicU64::new(1_000);
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&reads);
        let system = System::with(
            fixed(&[]),
            Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(Some(Settings::default()))
            }),
            || NOW.load(Ordering::SeqCst),
        );
        let route = || system.route("a.test").unwrap();
        route();
        route();
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        NOW.fetch_add(KEEP_SECONDS, Ordering::SeqCst);
        route();
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        system.describe();
        route();
        assert_eq!(reads.load(Ordering::SeqCst), 3);
        // The clock was set back.
        NOW.store(5, Ordering::SeqCst);
        route();
        assert_eq!(reads.load(Ordering::SeqCst), 4);
        // Loopback asks nobody.
        NOW.store(5_000, Ordering::SeqCst);
        system.route("localhost").unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 4);
    }
}
