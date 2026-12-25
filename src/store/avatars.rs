//! The pictures beside a sender: their contact's photo, else the brand logo
//! (BIMI) their domain earned on genuine mail, else their domain's website
//! icon.
//!
//! Logos and icons come with the engine's snapshot and its
//! `SenderLogoChanged` and `SiteIconChanged` events. Photos are asked for
//! the first time an address shows, and asked again after the contacts
//! change. The engine fetches the icons of arriving mail's domains while
//! the preference is on; a domain of older mail is asked for the first time
//! it shows in a session.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    Command, DomainIcon, DomainLogo, MailboxId, MailboxRole, MessageId, SiteIcon, author_domain,
};
use nsh_core::element::ImageSrc;
use nsh_core::prelude::effect;

use super::Store;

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

pub(super) fn icon_map(icons: &[DomainIcon]) -> HashMap<String, ImageSrc> {
    icons
        .iter()
        .filter_map(|known| Some((known.domain.clone(), icon_src(&known.icon)?)))
        .collect()
}

/// The logo as an image; `None` when its SVG is not text.
pub(super) fn logo_src(logo: &fluxmail_proto::SenderLogo) -> Option<ImageSrc> {
    std::str::from_utf8(&logo.svg.0)
        .ok()
        .map(ImageSrc::svg_markup)
}

pub(super) fn logo_map(logos: &[DomainLogo]) -> HashMap<String, ImageSrc> {
    logos
        .iter()
        .filter_map(|known| Some((known.domain.clone(), logo_src(&known.logo)?)))
        .collect()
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
        if let Some(logo) = self.sender_logos.with(|logos| logos.get(&domain).cloned()) {
            return Some(logo);
        }
        if !site_icons {
            return None;
        }
        let icon = self.site_icons.with(|icons| icons.get(&domain).cloned());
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
        self.sender_logos.update(|logos| match src {
            Some(src) => {
                logos.insert(domain, src);
            }
            None => {
                logos.remove(&domain);
            }
        });
    }

    pub(super) fn set_icon(self, domain: String, icon: Option<&SiteIcon>) {
        let src = icon.and_then(icon_src);
        self.site_icons.update(|icons| match src {
            Some(src) => {
                icons.insert(domain, src);
            }
            None => {
                icons.remove(&domain);
            }
        });
    }

    /// Takes the icons of a new session's snapshot; domains without one are
    /// asked again as they show.
    pub(super) fn reset_icons(self, icons: &[DomainIcon]) {
        self.icon_requests.with(|requests| requests.asked.clear());
        self.site_icons.set(icon_map(icons));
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
