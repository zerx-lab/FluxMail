//! A sender domain's website icon: the picture of its mail when the domain
//! has no brand logo.
//!
//! The icon is fetched from the domain's own site (or its parents', up to
//! the last two labels) through the host's [`CertificateFetcher`], which
//! keeps requests out of the person's own network and bounds their size and
//! time. Only PNG and JPEG are kept; an ICO file gives its largest PNG
//! image. What a domain showed is kept and asked again after a while.
//!
//! Fetching runs on a few short-lived threads that drain a queue, so that
//! neither a request nor a sync round waits on a slow site. The domains of
//! newly arrived mail are queued at the end of each sync round while the
//! app has site icons on ([`Command::SetSiteIcons`]); the app queues the
//! domains of older mail as it shows them ([`Command::FetchSiteIcon`]).
//!
//! [`CertificateFetcher`]: crate::CertificateFetcher
//! [`Command::SetSiteIcons`]: fluxmail_proto::Command::SetSiteIcons
//! [`Command::FetchSiteIcon`]: fluxmail_proto::Command::FetchSiteIcon

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use fluxmail_proto::{
    AccountId, Bytes, DomainIcon, Event, JunkState, MailboxRole, MessageId, SiteIcon, author_domain,
};

use super::Engine;
use crate::shared::Shared;
use crate::{Error, SiteIconRecord, Storage};

/// How long a found icon holds before the site is asked again, in seconds.
const FOUND_RECHECK: i64 = 7 * 24 * 60 * 60;
/// How long a site without an icon is left alone, in seconds.
const MISSING_RECHECK: i64 = 24 * 60 * 60;
/// How many hosts of a domain are asked: the domain, then its parents.
const MAX_HOSTS: usize = 3;
/// The largest icon kept, in bytes.
const MAX_ICON: usize = 512 * 1024;
/// How much of a home page is searched for its icon links, in bytes.
const MAX_PAGE: usize = 512 * 1024;
/// How many domains are fetched at once.
const FETCHERS: usize = 4;
/// How many domains one round's arrivals queue at most.
const DOMAINS_PER_ROUND: usize = 16;

/// The domains waiting for their icon, and those being fetched.
#[derive(Default)]
pub(crate) struct Queue(Mutex<QueueState>);

#[derive(Default)]
struct QueueState {
    pending: VecDeque<String>,
    /// Pending or being fetched: queued again, a domain is skipped.
    known: HashSet<String>,
    /// How many fetcher threads run.
    running: usize,
}

/// Queues the domain's icon (`domain` is a normalized [`is_domain`] name),
/// starting a fetcher thread when fewer than [`FETCHERS`] run.
fn enqueue(shared: &Arc<Shared>, domain: String) {
    let start = {
        let mut queue = shared
            .site_icon_queue
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !queue.known.insert(domain.clone()) {
            return;
        }
        queue.pending.push_back(domain);
        let start = queue.running < FETCHERS;
        if start {
            queue.running += 1;
        }
        start
    };
    if !start {
        return;
    }
    let fetcher = Arc::clone(shared);
    let spawned = thread::Builder::new()
        .name("fluxmail-site-icon".to_owned())
        .spawn(move || drain(&fetcher));
    if let Err(error) = spawned {
        log::error!("cannot start a site icon fetcher: {error}");
        let mut queue = shared
            .site_icon_queue
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        queue.running -= 1;
        // With no fetcher left, nothing would ever take what waits.
        if queue.running == 0 {
            queue.pending.clear();
            queue.known.clear();
        }
    }
}

/// A fetcher thread: fetches queued domains until none waits.
fn drain(shared: &Shared) {
    loop {
        let next = {
            let mut queue = shared
                .site_icon_queue
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let next = queue.pending.pop_front();
            if next.is_none() {
                queue.running -= 1;
            }
            next
        };
        let Some(domain) = next else {
            return;
        };
        if let Err(error) = fetch(shared, &domain) {
            log::info!("cannot fetch the site icon of {domain}: {error}");
        }
        shared
            .site_icon_queue
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .known
            .remove(&domain);
    }
}

/// Whether the domain's icon was looked for lately: found within
/// [`FOUND_RECHECK`], missing within [`MISSING_RECHECK`].
fn fresh(record: &SiteIconRecord, now: i64) -> bool {
    let hold = if record.icon.is_some() {
        FOUND_RECHECK
    } else {
        MISSING_RECHECK
    };
    (0..hold).contains(&now.saturating_sub(record.checked_at))
}

/// Fetches the domain's icon unless it was asked lately; a change is told
/// to the subscribers. When no site answered at all (offline, say),
/// nothing is kept and the next request asks again.
fn fetch(shared: &Shared, domain: &str) -> Result<(), Error> {
    let now = shared.clock.now();
    let previous = shared.lock()?.site_icon(domain)?;
    if previous.as_ref().is_some_and(|record| fresh(record, now)) {
        return Ok(());
    }
    let get = |url: &str| shared.certificates.get(url);
    let Some(icon) = find_icon(domain, &get) else {
        return Ok(());
    };
    let previous = previous.and_then(|record| record.icon);
    let mut storage = shared.lock()?;
    storage.put_site_icon(&SiteIconRecord {
        domain: domain.to_owned(),
        icon: icon.clone(),
        checked_at: now,
    })?;
    if icon != previous {
        storage.publish(Event::SiteIconChanged {
            domain: domain.to_owned(),
            icon,
        });
    }
    Ok(())
}

/// Queues the icons of the domains that sent `arrivals`, mail that just
/// arrived in `account`, while site icons are on: each sender domain
/// without a brand logo whose icon was not looked for lately, junk aside.
pub(crate) fn learn_arrivals(
    shared: &Arc<Shared>,
    account: AccountId,
    arrivals: &[MessageId],
) -> Result<(), Error> {
    if arrivals.is_empty() || !shared.site_icons_on.load(Ordering::Acquire) {
        return Ok(());
    }
    let now = shared.clock.now();
    let mut due: Vec<String> = Vec::new();
    {
        let storage = shared.lock()?;
        for summary in storage.summaries(arrivals)? {
            if due.len() >= DOMAINS_PER_ROUND {
                break;
            }
            if summary.account != account || summary.junk_state() == JunkState::Junk {
                continue;
            }
            let Some(domain) = summary
                .from
                .as_ref()
                .and_then(|from| author_domain(&from.address))
                .filter(|domain| is_domain(domain))
            else {
                continue;
            };
            if due.contains(&domain) || !worth_fetching(&*storage, &domain, now)? {
                continue;
            }
            if storage
                .mailbox(summary.mailbox)?
                .is_some_and(|stored| stored.mailbox.role == MailboxRole::Junk)
            {
                continue;
            }
            due.push(domain);
        }
    }
    for domain in due {
        enqueue(shared, domain);
    }
    Ok(())
}

/// Whether the domain shows no brand logo and its icon was not looked for
/// lately.
fn worth_fetching(storage: &dyn Storage, domain: &str, now: i64) -> Result<bool, Error> {
    if storage
        .sender_logo(domain)?
        .is_some_and(|record| record.logo.is_some())
    {
        return Ok(false);
    }
    Ok(!storage
        .site_icon(domain)?
        .is_some_and(|record| fresh(&record, now)))
}

impl Engine {
    /// Every domain's icon that is known, by domain.
    pub(super) fn site_icons(&self) -> Result<Vec<DomainIcon>, Error> {
        Ok(self
            .shared
            .lock()?
            .site_icons()?
            .into_iter()
            .filter_map(|record| {
                Some(DomainIcon {
                    icon: record.icon?,
                    domain: record.domain,
                })
            })
            .collect())
    }

    /// Queues the domain's icon and returns at once; a change comes as an
    /// event.
    pub(super) fn fetch_site_icon(&self, domain: &str) -> Result<(), Error> {
        let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        if !is_domain(&domain) {
            return Err(Error::InvalidDomain(domain));
        }
        enqueue(&self.shared, domain);
        Ok(())
    }

    /// Whether the domains of arriving mail get their icons fetched.
    pub(super) fn set_site_icons(&self, enabled: bool) {
        self.shared.site_icons_on.store(enabled, Ordering::Release);
    }
}

/// Whether `name` looks like a public DNS name of two labels or more.
fn is_domain(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').count() >= 2
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

/// The domain, then its parents down to two labels, [`MAX_HOSTS`] at most.
fn hosts(domain: &str) -> Vec<&str> {
    let mut hosts = vec![domain];
    let mut rest = domain;
    while hosts.len() < MAX_HOSTS {
        match rest.split_once('.') {
            Some((_, parent)) if parent.contains('.') => {
                hosts.push(parent);
                rest = parent;
            }
            _ => break,
        }
    }
    hosts
}

/// The icon of the domain's site: `Some(None)` when a site answered but
/// has no icon, `None` when no request was answered at all.
fn find_icon(
    domain: &str,
    get: &dyn Fn(&str) -> Result<Vec<u8>, crate::RemoteError>,
) -> Option<Option<SiteIcon>> {
    let mut answered = false;
    let mut fetch = |url: &str| match get(url) {
        Ok(body) => {
            answered = true;
            Some(body)
        }
        Err(error) => {
            log::debug!("no site icon at {url}: {error}");
            None
        }
    };
    for host in hosts(domain) {
        let base = format!("https://{host}");
        let (touch, raster) = fetch(&format!("{base}/"))
            .map(|page| page_icons(page.get(..MAX_PAGE).unwrap_or(&page), &base))
            .unwrap_or_default();
        // Touch icons are large; a page's other icons are often 16 or 32
        // pixels, so the well-known touch icon goes before them.
        let mut urls: Vec<String> = Vec::new();
        for url in touch
            .into_iter()
            .chain([format!("{base}/apple-touch-icon.png")])
            .chain(raster)
            .chain([format!("{base}/favicon.ico")])
        {
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        for url in urls {
            if let Some(icon) = fetch(&url).and_then(icon_of) {
                return Some(Some(icon));
            }
        }
    }
    answered.then_some(None)
}

/// The image of a fetched icon file, when it is one the app shows: a PNG or
/// a JPEG, or the largest PNG inside an ICO file.
fn icon_of(body: Vec<u8>) -> Option<SiteIcon> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let (media_type, data) = if body.starts_with(PNG) {
        ("image/png", body)
    } else if body.starts_with(&[0xff, 0xd8, 0xff]) {
        ("image/jpeg", body)
    } else {
        ("image/png", ico_png(&body)?.to_vec())
    };
    (data.len() <= MAX_ICON).then(|| SiteIcon {
        media_type: media_type.to_owned(),
        data: Bytes(data),
    })
}

/// The largest PNG image of an ICO file.
fn ico_png(ico: &[u8]) -> Option<&[u8]> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let header = ico.get(..6)?;
    if header.get(..4)? != [0, 0, 1, 0] {
        return None;
    }
    let count = usize::from(u16::from_le_bytes([*header.get(4)?, *header.get(5)?]));
    let u32_at = |at: usize| -> Option<usize> {
        let bytes: [u8; 4] = ico.get(at..at.checked_add(4)?)?.try_into().ok()?;
        usize::try_from(u32::from_le_bytes(bytes)).ok()
    };
    (0..count)
        .filter_map(|index| {
            let entry = 6 + index * 16;
            // A width of 0 means 256 pixels.
            let width = match *ico.get(entry)? {
                0 => 256,
                width => u16::from(width),
            };
            let size = u32_at(entry + 8)?;
            let offset = u32_at(entry + 12)?;
            let image = ico.get(offset..offset.checked_add(size)?)?;
            image.starts_with(PNG).then_some((width, image))
        })
        .max_by_key(|(width, _)| *width)
        .map(|(_, image)| image)
}

/// The icons a home page links to, as `https` URLs: its touch icons, then
/// its PNG or JPEG icons, each larger first. `base` is the page's
/// `https://host`.
fn page_icons(page: &[u8], base: &str) -> (Vec<String>, Vec<String>) {
    let page = String::from_utf8_lossy(page);
    let lower = page.to_ascii_lowercase();
    let mut found: Vec<(u8, u32, String)> = Vec::new();
    let mut rest = 0;
    while let Some(start) = lower.get(rest..).and_then(|tail| tail.find("<link")) {
        let start = rest + start;
        let Some(end) = lower.get(start..).and_then(|tail| tail.find('>')) else {
            break;
        };
        let end = start + end;
        rest = end;
        let (Some(tag), Some(tag_lower)) = (page.get(start..end), lower.get(start..end)) else {
            continue;
        };
        let attributes = attributes(tag, tag_lower);
        let value = |name: &str| {
            attributes
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        let rel = value("rel").unwrap_or_default().to_ascii_lowercase();
        let rels: Vec<&str> = rel.split_ascii_whitespace().collect();
        let Some(href) = value("href").and_then(|href| absolute(href, base)) else {
            continue;
        };
        let size = value("sizes")
            .and_then(|sizes| sizes.split(['x', 'X']).next()?.trim().parse().ok())
            .unwrap_or(0);
        let rank = if rels.iter().any(|rel| rel.starts_with("apple-touch-icon")) {
            0
        } else if rels.contains(&"icon") {
            let kind = value("type").unwrap_or_default().to_ascii_lowercase();
            let path = href
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let raster = kind.contains("png")
                || kind.contains("jpeg")
                || [".png", ".jpg", ".jpeg"]
                    .iter()
                    .any(|suffix| path.ends_with(suffix));
            if !raster {
                continue;
            }
            1
        } else {
            continue;
        };
        found.push((rank, size, href));
    }
    // Stable: equal sizes keep the page's order.
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let (touch, raster): (Vec<_>, Vec<_>) = found.into_iter().partition(|(rank, ..)| *rank == 0);
    let urls = |found: Vec<(u8, u32, String)>| -> Vec<String> {
        found.into_iter().map(|(_, _, url)| url).collect()
    };
    (urls(touch), urls(raster))
}

/// The attributes of a tag's text (`<link …`), names lowercased and values
/// with `&amp;` decoded.
fn attributes(tag: &str, lower: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let bytes = tag.as_bytes();
    let mut at = tag.find(char::is_whitespace).unwrap_or(tag.len());
    loop {
        while bytes
            .get(at)
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b'/')
        {
            at += 1;
        }
        let name_start = at;
        while bytes
            .get(at)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'=' && *byte != b'/')
        {
            at += 1;
        }
        let Some(name) = lower.get(name_start..at).filter(|name| !name.is_empty()) else {
            break;
        };
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let mut value = String::new();
        if bytes.get(at) == Some(&b'=') {
            at += 1;
            while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                at += 1;
            }
            let (start, end) = match bytes.get(at) {
                Some(quote @ (b'"' | b'\'')) => {
                    let start = at + 1;
                    let end = bytes
                        .get(start..)
                        .and_then(|tail| tail.iter().position(|byte| byte == quote))
                        .map_or(bytes.len(), |end| start + end);
                    at = end + 1;
                    (start, end)
                }
                _ => {
                    let start = at;
                    while bytes
                        .get(at)
                        .is_some_and(|byte| !byte.is_ascii_whitespace())
                    {
                        at += 1;
                    }
                    (start, at)
                }
            };
            value = tag
                .get(start..end)
                .unwrap_or_default()
                .replace("&amp;", "&");
        }
        found.push((name.to_owned(), value));
    }
    found
}

/// `href` as an `https` URL against `base` (`https://host`); `None` for
/// any other scheme.
fn absolute(href: &str, base: &str) -> Option<String> {
    let href = href.trim();
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("https://") {
        Some(href.to_owned())
    } else if let Some(rest) = href.strip_prefix("//") {
        Some(format!("https://{rest}"))
    } else if href.starts_with('/') {
        Some(format!("{base}{href}"))
    } else if href.is_empty() || lower.contains(':') {
        None
    } else {
        Some(format!("{base}/{href}"))
    }
}

#[cfg(test)]
mod tests;
