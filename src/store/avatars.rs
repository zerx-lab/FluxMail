//! The pictures beside a sender: their contact's photo, else the brand logo
//! (BIMI) their domain earned on genuine mail, else their domain's website
//! icon.
//!
//! Logos and icons come from the local cache on first display and from
//! `SenderLogoChanged` and `SiteIconChanged` events. Photos are asked for
//! the first time an address shows, and asked again after the contacts
//! change. The engine fetches the icons of arriving mail's domains while
//! the preference is on; a domain of older mail is asked for the first time
//! it shows in a session.

use std::collections::{BTreeSet, HashMap, HashSet};

use fluxmail_proto::{
    Command, DomainPictures, MailboxId, MailboxRole, MessageId, Query, Response, SiteIcon,
    author_domain,
};
use nsh_core::element::ImageSrc;
use nsh_core::prelude::{batch, effect};

use super::{Load, Store};

/// The addresses whose photo was asked for since the contacts last
/// changed. A changed address book starts a new generation: an answer of
/// an older one is dropped.
#[derive(Default)]
pub(super) struct PhotoRequests {
    generation: u64,
    asked: HashSet<String>,
}

/// The domains whose website icon was asked for this session.
#[derive(Default)]
pub(super) struct IconRequests {
    asked: HashSet<String>,
    pending: BTreeSet<String>,
    loading: bool,
    generation: u64,
    /// Whether the person has site icons on; `None` until the preferences
    /// are followed.
    enabled: Option<bool>,
}

/// The icon as an image; `None` when it is not PNG or JPEG.
fn icon_src(icon: &SiteIcon) -> Option<ImageSrc> {
    crate::ui::contacts::photo_src(&fluxmail_proto::ContactPhoto {
        media_type: icon.media_type.clone(),
        data: icon.data.clone(),
    })
}

/// The logo as an image; `None` when its SVG is not text.
pub(super) fn logo_src(logo: &fluxmail_proto::SenderLogo) -> Option<ImageSrc> {
    std::str::from_utf8(&logo.svg.0)
        .ok()
        .map(ImageSrc::svg_markup)
}

impl Store {
    /// The picture of whoever uses `address`: their contact's photo, else,
    /// with `domain_pictures`, their domain's brand logo, else, with
    /// `site_icons` too, its website icon. Tracked. The first call for an
    /// address asks for its contact's photo; once there is none, the first
    /// for a domain without a logo asks for its icon.
    pub(crate) fn avatar(
        self,
        address: &str,
        domain_pictures: bool,
        site_icons: bool,
    ) -> Option<ImageSrc> {
        let key = address.trim().to_lowercase();
        if key.is_empty() {
            return None;
        }
        self.ask_photo(&key);
        let photo = self
            .contact_photos
            .with(|photos| photos.get(&key).cloned().flatten());
        if photo.is_some() {
            return photo;
        }
        if !domain_pictures {
            return None;
        }
        let domain = author_domain(&key)?;
        let logo = self.sender_logos.with(|logos| logos.get(&domain).cloned());
        if let Some(Some(logo)) = logo {
            return Some(logo);
        }
        let icon = self.site_icons.with(|icons| icons.get(&domain).cloned());
        if logo.is_none() || (site_icons && icon.is_none()) {
            self.ask_pictures(domain);
            return None;
        }
        if !site_icons {
            return None;
        }
        let icon = icon.flatten();
        if icon.is_none() && self.contact_photos.with(|photos| photos.contains_key(&key)) {
            self.ask_icon(domain);
        }
        icon
    }

    /// Whether the folder is a junk folder, whose mail shows no logo.
    pub(crate) fn is_junk_folder(self, mailbox: MailboxId) -> bool {
        self.mailboxes.with(|folders| {
            folders
                .iter()
                .any(|folder| folder.id == mailbox && folder.role == MailboxRole::Junk)
        })
    }

    /// Asks the engine to learn the logo of the message's sender domain
    /// from it; a change comes back as an event. A courtesy: a failure is
    /// only logged.
    pub(crate) fn check_sender_logo(self, message: MessageId) {
        self.run_operation(async move {
            if let Err(error) = self.send(Command::CheckSenderLogo { message }).await {
                log::info!("cannot check the sender logo of message {message}: {error:?}");
            }
        });
    }

    pub(super) fn set_logo(self, domain: String, logo: Option<&fluxmail_proto::SenderLogo>) {
        let src = logo.and_then(logo_src);
        self.sender_logos.update(|logos| {
            logos.insert(domain, src);
        });
    }

    pub(super) fn set_icon(self, domain: String, icon: Option<&SiteIcon>) {
        let src = icon.and_then(icon_src);
        self.site_icons.update(|icons| {
            icons.insert(domain, src);
        });
    }

    pub(super) fn reset_pictures(self) {
        self.icon_requests.with(|requests| {
            requests.generation = requests.generation.wrapping_add(1);
            requests.pending.clear();
            requests.asked.clear();
            requests.loading = false;
        });
        self.sender_logos.set(HashMap::new());
        self.site_icons.set(HashMap::new());
    }

    fn ask_pictures(self, domain: String) {
        if self.load() != Load::Ready {
            return;
        }
        let start = self.icon_requests.with(|requests| {
            requests.pending.insert(domain);
            if requests.loading {
                return None;
            }
            requests.loading = true;
            Some(requests.generation)
        });
        if let Some(generation) = start {
            self.run_operation(self.load_pictures(generation));
        }
    }

    async fn load_pictures(self, generation: u64) {
        loop {
            let domains = self.icon_requests.with(|requests| {
                if requests.generation != generation {
                    return Vec::new();
                }
                requests.loading = !requests.pending.is_empty();
                requests
                    .pending
                    .iter()
                    .take(DomainPictures::BATCH)
                    .cloned()
                    .collect()
            });
            if domains.is_empty() {
                return;
            }
            let reply = self
                .request(Query::DomainPictures {
                    domains: domains.clone(),
                })
                .await;
            let pictures: HashMap<_, _> = match reply {
                Ok(Response::DomainPictures(rows)) => rows
                    .into_iter()
                    .map(|row| (row.domain, (row.logo, row.icon)))
                    .collect(),
                _ => HashMap::new(),
            };
            let current = self.icon_requests.with(|requests| {
                if requests.generation != generation {
                    return false;
                }
                for domain in &domains {
                    requests.pending.remove(domain);
                    if !pictures.contains_key(domain) {
                        // A failed local read is no reason to contact the site.
                        requests.asked.insert(domain.clone());
                    }
                }
                true
            });
            if !current {
                return;
            }
            // An event can add or remove either picture while this batch is pending.
            batch(|| {
                self.sender_logos.update(|logos| {
                    for domain in &domains {
                        logos
                            .entry(domain.clone())
                            .or_insert_with(|| pictures.get(domain)?.0.as_ref().and_then(logo_src));
                    }
                });
                self.site_icons.update(|icons| {
                    for domain in domains {
                        icons.entry(domain.clone()).or_insert_with(|| {
                            pictures.get(&domain)?.1.as_ref().and_then(icon_src)
                        });
                    }
                });
            });
        }
    }

    /// Keeps the engine's fetching of arriving mail's site icons as the
    /// preference says, now and whenever it changes.
    pub(crate) fn follow_site_icons(self, prefs: crate::store::Preferences) {
        effect(move || {
            let enabled = prefs.site_icons();
            self.icon_requests
                .with(|requests| requests.enabled = Some(enabled));
            self.push_site_icons();
        });
    }

    /// Tells the engine the preference (again: a new session's engine does
    /// not know it).
    pub(super) fn push_site_icons(self) {
        let Some(enabled) = self.icon_requests.with(|requests| requests.enabled) else {
            return;
        };
        if self.backend.with(|backend| backend.is_none()) {
            // The session sends it once the backend is up.
            return;
        }
        self.run_operation(async move {
            if let Err(error) = self.send(Command::SetSiteIcons { enabled }).await {
                log::info!("cannot set site icons: {error:?}");
            }
        });
    }

    /// Asks the engine for the domain's icon, unless it was asked this
    /// session; the engine fetches in the background.
    fn ask_icon(self, domain: String) {
        if !self
            .icon_requests
            .with(|requests| requests.asked.insert(domain.clone()))
        {
            return;
        }
        self.run_operation(async move {
            if let Err(error) = self
                .send(Command::FetchSiteIcon {
                    domain: domain.clone(),
                })
                .await
            {
                log::info!("cannot fetch the site icon of {domain}: {error:?}");
            }
        });
    }

    /// Has every photo asked for again as it shows. Until its answer comes,
    /// the known one stays.
    pub(super) fn refresh_photos(self) {
        self.photo_requests.with(|requests| {
            requests.generation = requests.generation.wrapping_add(1);
            requests.asked.clear();
        });
        // The views that show one look again, and so ask.
        self.contact_photos.update(|_| {});
    }

    /// Asks for the photo of `address`, unless it was asked for since the
    /// contacts last changed.
    fn ask_photo(self, address: &str) {
        let generation = self.photo_requests.with(|requests| {
            if requests.asked.contains(address) {
                return None;
            }
            requests.asked.insert(address.to_owned());
            Some(requests.generation)
        });
        let Some(generation) = generation else {
            return;
        };
        let address = address.to_owned();
        self.run_operation(async move {
            let photo = match self.contacts_by_email(address.clone()).await {
                Ok(cards) => Some(cards.iter().find_map(|card| {
                    card.fields
                        .photo
                        .as_ref()
                        .and_then(crate::ui::contacts::photo_src)
                })),
                Err(error) => {
                    log::info!("cannot look up the contact photo of an address: {error:?}");
                    None
                }
            };
            if self
                .photo_requests
                .with(|requests| requests.generation == generation)
            {
                self.contact_photos.update(|photos| match photo {
                    Some(photo) => {
                        photos.insert(address, photo);
                    }
                    // No answer: a photo known from before stays.
                    None => {
                        photos.entry(address).or_insert(None);
                    }
                });
            }
        });
    }
}
