//! A sender domain's website icon: the picture of its mail when the domain
//! has no brand logo.
//!
//! The icon is fetched from the domain's own site (or its parent's, or that
//! of the domain its owner registered) through the host's
//! [`CertificateFetcher`], which keeps requests out of the person's own
//! network and bounds their size and time. PNG and JPEG are kept as they
//! are; ICO, BMP, GIF, WebP and SVG icons, and those a page inlines as
//! `data:` URLs, are re-encoded as PNG of at most [`ICON_SIDE`] pixels a
//! side. What a domain showed is kept and asked again after a while.
//!
//! Fetching runs on a few short-lived threads that drain a queue, so that
//! neither a request nor a sync round waits on a slow site. The domains of
//! newly arrived mail are queued at the end of each sync round while the
//! app has site icons on ([`Command::SetSiteIcons`]); the app queues the
//! domains of older mail as it shows them ([`Command::FetchSiteIcon`]). A
//! domain none of whose sites answered (offline, or there is none) is asked
//! again after rounds that did reach the mail server, ever less often, and
//! in the end only when it sends mail or is shown again.
//!
//! [`CertificateFetcher`]: crate::CertificateFetcher
//! [`Command::SetSiteIcons`]: fluxmail_proto::Command::SetSiteIcons
//! [`Command::FetchSiteIcon`]: fluxmail_proto::Command::FetchSiteIcon

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::{panic, thread};

use fluxmail_proto::{
    AccountId, Bytes, DomainIcon, Event, JunkState, MailboxRole, MessageId, SiteIcon, author_domain,
};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{
    BufferQueue, StartTag, Tag, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerResult,
    states::RawKind,
};
use image::{DynamicImage, GenericImageView};
use url::Url;

use super::Engine;
use crate::shared::Shared;
use crate::{Error, HttpAnswer, RemoteError, RemoteErrorKind, SiteIconRecord, Storage};

/// How long a found icon holds before the site is asked again, in seconds.
const FOUND_RECHECK: i64 = 7 * 24 * 60 * 60;
/// How long a site without an icon is left alone, in seconds.
const MISSING_RECHECK: i64 = 24 * 60 * 60;
/// How long a domain is left alone after each time that none of its sites
/// answered, in seconds; after the last it is forgotten. Each request tells
/// the sender that the person is online.
const UNANSWERED_RECHECKS: [i64; 3] = [60, 30 * 60, MISSING_RECHECK];
/// The largest file kept as it is, in bytes.
const MAX_ICON: usize = 512 * 1024;
/// How much of a home page is searched for its icon links, in bytes. Some
/// put a megabyte of styles before them, some have them at its end.
const MAX_PAGE: usize = 2 * 1024 * 1024;
/// A page is read in steps of this many bytes.
const STEP: usize = 512;
/// How often a page may have an attribute compared with another. The
/// tokenizer compares each one of a tag with all before it, so a tag costs
/// the square of their number; this is one of 32,000.
const MAX_COMPARED: usize = 512 * 1024 * 1024;
/// How many of a page's touch icons are tried, and how many of its others.
const MAX_LINKS: usize = 4;
/// How many requests a host may leave unanswered before it is asked no more.
const MAX_FAILED: usize = 2;
/// How many domains are fetched at once.
const FETCHERS: usize = 4;
/// How many domains one round's arrivals queue at most, and how many
/// postponed ones a round does.
const DOMAINS_PER_ROUND: usize = 16;
/// The largest side of a re-encoded icon, in pixels: a larger image is
/// scaled down, an SVG is drawn at this size.
const ICON_SIDE: u16 = 256;
/// The largest image decoded, in pixels a side.
const MAX_DECODED_SIDE: u32 = 4096;
/// The most memory one decoding may take, in bytes.
const MAX_DECODED_BYTES: u64 = 64 * 1024 * 1024;

/// The domains waiting for their icon, and those being fetched.
#[derive(Default)]
pub(crate) struct Queue(Mutex<QueueState>);

#[derive(Default)]
struct QueueState {
    /// Whether the domains of arriving mail are queued.
    on: bool,
    /// How often that was turned off: a search that began before stops.
    stops: u64,
    pending: VecDeque<String>,
    /// Pending or being fetched: queued again, a domain is skipped.
    known: HashSet<String>,
    /// How many fetcher threads run.
    running: usize,
    /// The domains to ask again later: none of their sites answered, or
    /// icons were turned off while they waited.
    postponed: HashMap<String, Postponed>,
}

/// Since when a domain is left alone, for the wait of this number among the
/// [`UNANSWERED_RECHECKS`].
struct Postponed {
    since: i64,
    wait: usize,
}

impl Queue {
    fn state(&self) -> MutexGuard<'_, QueueState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl QueueState {
    /// Leaves a domain alone that did not answer, longer each time, and
    /// forgets it in the end.
    fn postpone(&mut self, domain: String, since: i64) {
        let wait = self.postponed.get(&domain).map_or(0, |last| last.wait + 1);
        if wait < UNANSWERED_RECHECKS.len() {
            self.postponed.insert(domain, Postponed { since, wait });
        } else {
            self.postponed.remove(&domain);
        }
    }

    /// Leaves a domain for later whose turn did not come.
    fn put_off(&mut self, domain: String, since: i64) {
        self.postponed
            .entry(domain)
            .or_insert(Postponed { since, wait: 0 });
    }

    /// Whether a domain was not left alone for long enough yet.
    fn waits(&self, domain: &str, now: i64) -> bool {
        self.postponed.get(domain).is_some_and(|last| {
            let wait = UNANSWERED_RECHECKS.get(last.wait).copied().unwrap_or(0);
            (0..wait).contains(&now.saturating_sub(last.since))
        })
    }

    /// Some of the postponed domains left alone for long enough.
    fn due(&self, now: i64) -> Vec<String> {
        self.postponed
            .keys()
            .filter(|domain| !self.waits(domain, now) && !self.known.contains(*domain))
            .take(DOMAINS_PER_ROUND)
            .cloned()
            .collect()
    }
}

/// Queues the domain's icon (`domain` is a normalized [`is_domain`] name),
/// starting a fetcher thread when fewer than [`FETCHERS`] run. One that was
/// `learned` of from mail is queued only while site icons are on, and not
/// when another round had it asked meanwhile.
fn enqueue(shared: &Arc<Shared>, domain: String, learned: bool) {
    let now = shared.clock.now();
    let start = {
        let mut queue = shared.site_icon_queue.state();
        if learned && (!queue.on || queue.waits(&domain, now))
            || !queue.known.insert(domain.clone())
        {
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
        let mut queue = shared.site_icon_queue.state();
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
        let (next, stops) = {
            let mut queue = shared.site_icon_queue.state();
            let next = queue.pending.pop_front();
            if next.is_none() {
                queue.running -= 1;
            }
            (next, queue.stops)
        };
        let Some(domain) = next else {
            return;
        };
        let fetched = fetch(shared, &domain, stops).unwrap_or_else(|error| {
            log::info!("cannot fetch the site icon of {domain}: {error}");
            Fetched::Done
        });
        let now = shared.clock.now();
        let mut queue = shared.site_icon_queue.state();
        queue.known.remove(&domain);
        match fetched {
            Fetched::Done => {
                queue.postponed.remove(&domain);
            }
            Fetched::Unanswered => queue.postpone(domain, now),
            Fetched::Stopped => queue.put_off(domain, now),
        }
    }
}

/// What became of a domain whose turn came.
#[derive(Debug, PartialEq, Eq)]
enum Fetched {
    /// What its sites show is kept.
    Done,
    /// None of its sites answered: nothing is kept.
    Unanswered,
    /// Site icons were turned off before all its sites were asked.
    Stopped,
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
/// to the subscribers. A known icon stays while the domain's own site is
/// down, and until all its sites are read whole and show none. Asks nothing
/// more once site icons were turned off more than `stops` times.
fn fetch(shared: &Shared, domain: &str, stops: u64) -> Result<Fetched, Error> {
    let now = shared.clock.now();
    let previous = shared.lock()?.site_icon(domain)?;
    if previous.as_ref().is_some_and(|record| fresh(record, now)) {
        return Ok(Fetched::Done);
    }
    let stopped = || shared.site_icon_queue.state().stops != stops;
    let search = find_icon(domain, &|url| {
        if stopped() {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "site icons were turned off",
            ));
        }
        shared.certificates.fetch(url)
    });
    let previous = previous.and_then(|record| record.icon);
    let icon = match search {
        Search::Found(icon) => Some(icon),
        Search::Substitute(icon) => previous.clone().or(Some(icon)),
        _ if stopped() => return Ok(Fetched::Stopped),
        Search::Missing => None,
        Search::CutOff if previous.is_none() => return Ok(Fetched::Unanswered),
        Search::Unsure | Search::CutOff => previous.clone(),
        Search::Unanswered => return Ok(Fetched::Unanswered),
    };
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
    Ok(Fetched::Done)
}

/// Queues the icons of the domains that sent `arrivals`, mail that just
/// arrived in `account`, while site icons are on: each domain without a
/// brand logo whose icon was not looked for lately, junk and senders whose
/// contact has a photo aside.
/// Also queues some of the postponed domains that are due when the round
/// `reached` its server, so the network is there.
pub(crate) fn learn_arrivals(
    shared: &Arc<Shared>,
    account: AccountId,
    arrivals: &[MessageId],
    reached: bool,
) -> Result<(), Error> {
    let now = shared.clock.now();
    let postponed = {
        let queue = shared.site_icon_queue.state();
        if !queue.on {
            return Ok(());
        }
        if reached { queue.due(now) } else { Vec::new() }
    };
    if postponed.is_empty() && arrivals.is_empty() {
        return Ok(());
    }
    let mut again: Vec<String> = Vec::new();
    let mut due: Vec<String> = Vec::new();
    {
        let storage = shared.lock()?;
        for domain in postponed {
            if worth_fetching(&*storage, &domain, now)? {
                again.push(domain);
            } else {
                shared.site_icon_queue.state().postponed.remove(&domain);
            }
        }
        for summary in storage.summaries(arrivals)? {
            if due.len() >= DOMAINS_PER_ROUND {
                break;
            }
            if summary.account != account || summary.junk_state() == JunkState::Junk {
                continue;
            }
            let Some(from) = summary.from else {
                continue;
            };
            let Some(domain) = author_domain(&from.address).filter(|domain| is_domain(domain))
            else {
                continue;
            };
            if due.contains(&domain)
                || shared
                    .site_icon_queue
                    .state()
                    .postponed
                    .contains_key(&domain)
                || !worth_fetching(&*storage, &domain, now)?
                || has_photo(&*storage, &from.address)?
            {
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
    // New mail is what the person looks at first.
    for domain in due.into_iter().chain(again) {
        enqueue(shared, domain, true);
    }
    Ok(())
}

/// Whether a contact with this address has a photo, which goes before any
/// icon.
fn has_photo(storage: &dyn Storage, address: &str) -> Result<bool, Error> {
    Ok(storage
        .contacts_by_email(address)?
        .iter()
        .any(|stored| stored.contact.fields.photo.is_some()))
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
        enqueue(&self.shared, domain, false);
        Ok(())
    }

    /// Whether the domains of arriving mail get their icons fetched. Turned
    /// off, the domains that wait and those being asked are left until it is
    /// on again.
    pub(super) fn set_site_icons(&self, enabled: bool) {
        let now = self.shared.clock.now();
        let mut queue = self.shared.site_icon_queue.state();
        queue.on = enabled;
        if enabled {
            return;
        }
        queue.stops += 1;
        while let Some(domain) = queue.pending.pop_front() {
            queue.known.remove(&domain);
            queue.put_off(domain, now);
        }
    }
}

/// Whether `name` looks like a public DNS name of two labels or more. One
/// that ends in a number (`10.1`, `0x7f`) is an address in a URL.
fn is_domain(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').count() >= 2
        && name
            .rsplit('.')
            .next()
            .is_some_and(|top| top.starts_with(|first: char| first.is_ascii_alphabetic()))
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

/// The domain its owner registered `domain` under; `None` for a suffix
/// others register theirs under (`co.uk`, `github.io`).
fn registered(domain: &str) -> Option<&str> {
    psl::domain_str(domain)
}

/// The hosts that may have the domain's site: the domain, its parent and the
/// registered domain, then that one's `www`, where many a site is only.
fn hosts(domain: &str) -> Vec<String> {
    let mut hosts = vec![domain.to_owned()];
    // The `www` of a suffix is another's, like any name under it.
    let Some(registered) = registered(domain) else {
        return hosts;
    };
    if domain != registered {
        hosts.extend(domain.split_once('.').map(|(_, parent)| parent.to_owned()));
        hosts.push(registered.to_owned());
        hosts.dedup();
    }
    let www = format!("www.{registered}");
    if !hosts.contains(&www) {
        hosts.push(www);
    }
    hosts
}

/// What asking for a domain's icon came to.
#[derive(Debug, PartialEq, Eq)]
enum Search {
    Found(SiteIcon),
    /// Found on a site above the domain's own, which is down for now.
    Substitute(SiteIcon),
    /// All was read whole and there is none.
    Missing,
    /// Something answered, but not all that may name an icon or be one.
    Unsure,
    /// As [`Unsure`](Self::Unsure), as a site fell silent while it was
    /// asked: the network may have gone.
    CutOff,
    /// Nothing answered: offline, or there is no site.
    Unanswered,
}

/// Looks for the icon on the sites of the domain's [`hosts`].
fn find_icon(domain: &str, fetch: &dyn Fn(&str) -> Result<HttpAnswer, RemoteError>) -> Search {
    let site = registered(domain).unwrap_or(domain);
    let mut sites = Sites {
        fetch,
        site,
        homes: HashSet::new(),
        asked: HashSet::new(),
        failed: HashMap::new(),
        down: HashSet::new(),
        cut_off: false,
    };
    let mut all = None;
    for host in hosts(domain) {
        let Some(latest) = sites.ask(&host) else {
            continue;
        };
        if let Search::Found(icon) = latest {
            return if host != domain && sites.down.contains(domain) {
                Search::Substitute(icon)
            } else {
                Search::Found(icon)
            };
        }
        // Any of them may be the one that showed the known icon.
        all = Some(match all {
            Some(before) if before != latest => Search::Unsure,
            _ => latest,
        });
    }
    match all.unwrap_or(Search::Unanswered) {
        Search::Unsure if sites.cut_off => Search::CutOff,
        all => all,
    }
}

/// The sites one search goes through.
struct Sites<'a> {
    fetch: &'a dyn Fn(&str) -> Result<HttpAnswer, RemoteError>,
    /// The domain its owner registered.
    site: &'a str,
    /// The home pages read, and where their redirects led.
    homes: HashSet<String>,
    /// The icons asked for, and where their redirects led.
    asked: HashSet<String>,
    /// How many requests each host and port left unanswered.
    failed: HashMap<String, usize>,
    /// The hosts whose home page failed for now.
    down: HashSet<String>,
    /// Whether a host answered at first and then no more.
    cut_off: bool,
}

impl Sites<'_> {
    fn fetch(&mut self, url: &str) -> Option<HttpAnswer> {
        let host = Url::parse(url).ok()?.authority().to_owned();
        let failed = self.failed.entry(host).or_default();
        if *failed >= MAX_FAILED {
            return None;
        }
        match (self.fetch)(url) {
            Ok(mut answer) => {
                // A redirect may name the port that goes without saying.
                if let Ok(url) = Url::parse(&answer.url) {
                    answer.url = url.into();
                }
                Some(answer)
            }
            Err(error) => {
                log::debug!("no answer from {url}: {error}");
                *failed += 1;
                None
            }
        }
    }

    /// Whether `host` is the owner's main site, not a subdomain.
    fn is_main(&self, host: &str) -> bool {
        host.strip_prefix("www.").unwrap_or(host) == self.site
    }

    /// Looks for the icon on the site of `host`; `None` when another host
    /// already led there.
    fn ask(&mut self, host: &str) -> Option<Search> {
        let home = Url::parse(&format!("https://{host}/")).ok()?;
        if !self.homes.insert(home.as_str().to_owned()) {
            return None;
        }
        // A subdomain that only leads to a service its owner uses (their
        // webmail, a sign-in page) would show that one's icon.
        let site = self.site;
        let mut main = self.is_main(host);
        let elsewhere = |url: &str, main: bool| {
            let url = Url::parse(url).ok();
            !main && url.as_ref().and_then(Url::domain).and_then(registered) != Some(site)
        };
        let mut answered = false;
        let mut silent = false;
        let mut whole = false;
        let mut urls = Vec::new();
        if let Some(answer) = self.fetch(home.as_str()) {
            answered = true;
            if matches!(answer.status, 429 | 500..=599) {
                self.down.insert(host.to_owned());
            }
            whole = is_final(&answer);
            if elsewhere(&answer.url, main) {
                return Some(if whole {
                    Search::Missing
                } else {
                    Search::Unsure
                });
            }
            let landed = Url::parse(&answer.url).unwrap_or_else(|_| home.clone());
            self.homes.insert(landed.as_str().to_owned());
            main |= landed.host_str().is_some_and(|host| self.is_main(host));
            // An error's page names none.
            let icons = answer
                .into_body()
                .ok()
                .map(|page| page_icons(&page, &landed));
            whole &= icons.as_ref().is_none_or(|icons| icons.whole);
            let icons = icons.unwrap_or_default();
            // Touch icons are large; a page's other icons are often 16 or 32
            // pixels, so the well-known touch icon goes before them.
            urls.extend(icons.touch);
            urls.extend(resolve(&landed, TOUCH_ICON));
            urls.extend(icons.others);
            urls.extend(resolve(&landed, FAVICON));
            urls.extend(resolve(&home, TOUCH_ICON));
        }
        // The host may have what the site it leads to has not, and an icon
        // where its home page fails.
        urls.extend(resolve(&home, FAVICON));

        for url in urls {
            let body = if url.starts_with("data:") {
                data_url(&url)
            } else if !self.asked.insert(url.clone()) {
                None
            } else if let Some(answer) = self.fetch(&url) {
                answered = true;
                silent = false;
                whole &= is_final(&answer);
                // What a subdomain has itself is not the main site's, even
                // if its home page leads there.
                let own = Url::parse(&url).is_ok_and(|url| url.host() == home.host());
                let main = if own { self.is_main(host) } else { main };
                // Its page may name an icon kept elsewhere.
                if elsewhere(&answer.url, main) && !elsewhere(&url, main) {
                    // The main site may name the same one.
                    self.asked.remove(&url);
                    None
                } else {
                    self.asked.insert(answer.url.clone());
                    answer.into_body().ok()
                }
            } else {
                silent = true;
                whole = false;
                None
            };
            if let Some(icon) = body.and_then(icon_of) {
                return Some(Search::Found(icon));
            }
        }
        self.cut_off |= answered && silent;
        Some(match (answered, whole) {
            (false, _) => Search::Unanswered,
            (true, false) => Search::Unsure,
            (true, true) => Search::Missing,
        })
    }
}

const TOUCH_ICON: &str = "/apple-touch-icon.png";
const FAVICON: &str = "/favicon.ico";

/// Whether an answer says for good what is at its URL. One to who may be a
/// robot does not: it is an error, or accepted with nothing in it.
fn is_final(answer: &HttpAnswer) -> bool {
    match answer.status {
        200 => !answer.body.is_empty(),
        404 | 410 => true,
        _ => false,
    }
}

/// The image of a fetched icon file as one the app shows: a PNG or a JPEG of
/// up to [`MAX_ICON`] as it is, any other image (the largest of an ICO file,
/// the first frame of an animation) as PNG. `None` for what is no image, or
/// a blank one.
fn icon_of(body: Vec<u8>) -> Option<SiteIcon> {
    // The file is a stranger's: a decoder that panics on it read no image,
    // and the thread goes on to the next domain.
    panic::catch_unwind(|| decode(body)).ok().flatten()
}

fn decode(body: Vec<u8>) -> Option<SiteIcon> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let (media_type, data) = if is_svg(&body) {
        ("image/png", png_of(&draw(&body)?)?)
    } else {
        let image = raster(&body)?;
        if is_blank(&image) {
            return None;
        }
        let keep = body.len() <= MAX_ICON;
        if keep && body.starts_with(PNG) {
            ("image/png", body)
        } else if keep && body.starts_with(&[0xff, 0xd8, 0xff]) {
            ("image/jpeg", body)
        } else {
            ("image/png", png_of(&scaled(image))?)
        }
    };
    Some(SiteIcon {
        media_type: media_type.to_owned(),
        data: Bytes(data),
    })
}

/// Whether the file is an SVG document: markup whose start names `<svg`.
fn is_svg(body: &[u8]) -> bool {
    let head = body.get(..1024).unwrap_or(body);
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    head.trim_ascii_start().starts_with(b"<")
        && head
            .windows(4)
            .any(|window| window.eq_ignore_ascii_case(b"<svg"))
}

/// An SVG drawn as a square of [`ICON_SIDE`] pixels, centered.
fn draw(svg: &[u8]) -> Option<DynamicImage> {
    use resvg::tiny_skia;

    let (_, tree) = crate::svg::drawable(std::str::from_utf8(svg).ok()?)?;
    let size = tree.size();
    let side = f32::from(ICON_SIDE);
    let scale = side / size.width().max(size.height());
    let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(
        (side - size.width() * scale) / 2.0,
        (side - size.height() * scale) / 2.0,
    );
    let mut pixmap = tiny_skia::Pixmap::new(u32::from(ICON_SIDE), u32::from(ICON_SIDE))?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    image::RgbaImage::from_raw(pixmap.width(), pixmap.height(), pixmap.take_demultiplied())
        .map(DynamicImage::ImageRgba8)
}

/// A raster image of a format sites use. The app's attachment previews link
/// decoders for more, which a site has no use for.
fn raster(body: &[u8]) -> Option<DynamicImage> {
    use image::ImageFormat::{Bmp, Gif, Ico, Jpeg, Png, WebP};

    let mut reader = image::ImageReader::new(std::io::Cursor::new(body))
        .with_guessed_format()
        .ok()?;
    if !matches!(reader.format()?, Bmp | Gif | Ico | Jpeg | Png | WebP) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODED_SIDE);
    limits.max_image_height = Some(MAX_DECODED_SIDE);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    reader.decode().ok()
}

/// The image within [`ICON_SIDE`] pixels a side, in its own shape.
fn scaled(image: DynamicImage) -> DynamicImage {
    let side = u32::from(ICON_SIDE);
    if image.width() > side || image.height() > side {
        image.resize(side, side, image::imageops::FilterType::Triangle)
    } else {
        image
    }
}

/// Whether every pixel is transparent.
fn is_blank(image: &DynamicImage) -> bool {
    image.pixels().all(|(_, _, pixel)| {
        let [.., alpha] = pixel.0;
        alpha == 0
    })
}

/// The image as PNG; `None` when it is blank.
fn png_of(image: &DynamicImage) -> Option<Vec<u8>> {
    if is_blank(image) {
        return None;
    }
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// The bytes of a `data:` URL, base64 or percent-encoded.
fn data_url(url: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;

    let (meta, data) = url.strip_prefix("data:")?.split_once(',')?;
    let data: Vec<u8> = percent_encoding::percent_decode_str(data).collect();
    if meta.to_ascii_lowercase().ends_with(";base64") {
        let data: Vec<u8> = data
            .into_iter()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        base64::engine::general_purpose::STANDARD.decode(data).ok()
    } else {
        Some(data)
    }
}

/// The icons a home page links to, as `https` or `data:` URLs, the first
/// [`MAX_LINKS`] of each kind.
#[derive(Default)]
struct PageIcons {
    touch: Vec<String>,
    others: Vec<String>,
    /// Whether the page was read to its end.
    whole: bool,
}

/// The icons of the page at `url`, larger ones first (a scalable one, SVG or
/// of `sizes="any"`, largest). As in a browser, its body may link to them
/// too: some servers send the head before they know what goes there.
fn page_icons(page: &[u8], url: &Url) -> PageIcons {
    let text = String::from_utf8_lossy(page.get(..MAX_PAGE).unwrap_or(page));
    let mut rest = text.as_ref();
    let mut tokenizer = Tokenizer::new(Links::default(), Default::default());
    let mut compared = 0;
    while !rest.is_empty() && compared <= MAX_COMPARED {
        let (step, after) = rest.split_at(rest.floor_char_boundary(STEP));
        rest = after;
        // One of these is before each attribute.
        let marks = step
            .bytes()
            .filter(|byte| byte.is_ascii_whitespace() || matches!(byte, b'"' | b'\'' | b'/'))
            .count();
        tokenizer.sink.marks += marks;
        compared += tokenizer.sink.marks * marks;
        let mut input = BufferQueue::default();
        input.push_back(StrTendril::from_slice(step));
        // The links treat scripts as raw text and never suspend parsing.
        let result = tokenizer.feed(&mut input);
        debug_assert!(matches!(result, TokenizerResult::Done));
    }
    let Links {
        base, mut icons, ..
    } = tokenizer.sink;
    let whole = rest.is_empty() && page.len() <= MAX_PAGE;

    let base = base
        .and_then(|href| url.join(href.trim()).ok())
        .filter(|base| !base.cannot_be_a_base());
    let base = base.as_ref().unwrap_or(url);
    // Stable: equal sizes keep the page's order.
    icons.sort_by_key(|icon| std::cmp::Reverse(icon.size));
    let (touch, others): (Vec<_>, Vec<_>) = icons.into_iter().partition(|icon| icon.touch);
    let urls = |icons: Vec<IconLink>| -> Vec<String> {
        icons
            .iter()
            .filter_map(|icon| resolve(base, &icon.href))
            .take(MAX_LINKS)
            .collect()
    };
    PageIcons {
        touch: urls(touch),
        others: urls(others),
        whole,
    }
}

/// What a page says of its icons.
#[derive(Default)]
struct Links {
    /// The `href` of its first `<base>` with one, where its links start from.
    base: Option<String>,
    icons: Vec<IconLink>,
    /// How many characters that may end an attribute were read since a token
    /// ended.
    marks: usize,
}

/// A `<link>` to an icon.
struct IconLink {
    href: String,
    touch: bool,
    /// The largest side it is said to have, in pixels; 0 when it is not.
    size: u32,
}

impl IconLink {
    /// `None` for a link to something else.
    fn of(tag: &Tag) -> Option<Self> {
        let href = attribute(tag, "href")?;
        let rel = attribute(tag, "rel")?.to_ascii_lowercase();
        let mut rels = rel.split_ascii_whitespace();
        let touch = rels.clone().any(|rel| rel.starts_with("apple-touch-icon"));
        if !touch && !rels.any(|rel| rel == "icon") {
            return None;
        }
        let sizes = attribute(tag, "sizes").unwrap_or_default();
        let media_type = attribute(tag, "type").unwrap_or_default();
        let path = href.split(['?', '#']).next().unwrap_or_default();
        let scalable = sizes.trim().eq_ignore_ascii_case("any")
            || media_type.to_ascii_lowercase().contains("svg")
            || path.to_ascii_lowercase().ends_with(".svg")
            || is_image_data(href) && href.to_ascii_lowercase().contains("image/svg");
        let size = if scalable {
            u32::MAX
        } else {
            sizes
                .split_ascii_whitespace()
                .filter_map(|size| size.split(['x', 'X']).next()?.parse().ok())
                .max()
                .unwrap_or(0)
        };
        Some(Self {
            href: href.to_owned(),
            touch,
            size,
        })
    }
}

/// The value of a tag's attribute.
fn attribute<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|attribute| attribute.name.local.as_ref() == name)
        .map(|attribute| attribute.value.as_ref())
}

impl TokenSink for Links {
    type Handle = ();

    fn process_token(&mut self, token: Token, _: u64) -> TokenSinkResult<()> {
        use TokenSinkResult::{Continue, RawData};
        // An error may come in the middle of a tag.
        if !matches!(token, Token::ParseError(_)) {
            self.marks = 0;
        }
        let Token::TagToken(tag) = token else {
            return Continue;
        };
        if tag.kind != StartTag {
            return Continue;
        }
        match tag.name.as_ref() {
            "script" => return RawData(RawKind::ScriptData),
            "title" | "textarea" => return RawData(RawKind::Rcdata),
            "style" | "noscript" | "iframe" | "xmp" | "noembed" | "noframes" => {
                return RawData(RawKind::Rawtext);
            }
            "base" if self.base.is_none() => {
                self.base = attribute(&tag, "href").map(str::to_owned);
            }
            "link" => self.icons.extend(IconLink::of(&tag)),
            _ => {}
        }
        Continue
    }
}

/// `href` on the page at `base` as an `https` URL (a site that still says
/// `http` is asked over `https`), or an image `data:` URL as it is; `None`
/// for any other scheme.
fn resolve(base: &Url, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    if is_image_data(href) {
        return href.split_once(':').map(|(_, data)| format!("data:{data}"));
    }
    let mut url = base.join(href).ok()?;
    if url.scheme() == "http" {
        url.set_scheme("https").ok()?;
    }
    (url.scheme() == "https").then(|| url.into())
}

/// Whether `href` holds an image itself.
fn is_image_data(href: &str) -> bool {
    href.trim_start()
        .get(.."data:image/".len())
        .is_some_and(|start| start.eq_ignore_ascii_case("data:image/"))
}

#[cfg(test)]
mod tests;
