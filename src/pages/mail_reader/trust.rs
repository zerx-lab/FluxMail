//! Who a message really comes from: a quiet mark beside the sender, the
//! answer in a sentence behind it, and the technical checks behind that.

use fluxmail_proto::{
    AccountId, AuthVerdict, DmarcPolicy, DmarcResult, Identity, MessageAuthentication, MessageId,
    SenderLogo, SpfVerdict, author_domain,
};
use nsh_core::prelude::*;

use super::{
    BodyHandle,
    protection::{Protected, protected},
};
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    store::{Message, Store},
    ui::{
        self, ButtonSize, Icon, Variant,
        reader::{
            person_popover,
            security::{
                Tone, check_row, fine_print, trust_card, trust_mark, trust_summary, warning,
            },
        },
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The sender's domain vouches for the message.
    Verified,
    /// Nothing vouches for it, and the domain does not ask to distrust that.
    Unconfirmed,
    /// It fails a check the domain asks receivers to enforce, or it claims
    /// two senders at once.
    Suspicious,
    /// The check could not run.
    Unavailable,
}

impl Verdict {
    fn tone(self) -> Tone {
        match self {
            Self::Suspicious => Tone::Alert,
            Self::Verified | Self::Unconfirmed | Self::Unavailable => Tone::Quiet,
        }
    }

    fn glyph(self) -> Icon {
        match self {
            Self::Verified => Icon::ShieldCheck,
            Self::Suspicious => Icon::ShieldAlert,
            Self::Unconfirmed | Self::Unavailable => Icon::ShieldOff,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Verified => "mail.reader.trust.verified",
            Self::Unconfirmed => "mail.reader.trust.unconfirmed",
            Self::Suspicious => "mail.reader.trust.suspicious",
            Self::Unavailable => "mail.reader.trust.unavailable",
        }
    }

    fn explanation(self) -> &'static str {
        match self {
            Self::Verified => "mail.reader.trust.verified_hint",
            Self::Unconfirmed => "mail.reader.trust.unconfirmed_hint",
            Self::Suspicious => "mail.reader.trust.suspicious_hint",
            Self::Unavailable => "mail.reader.trust.unavailable_hint",
        }
    }
}

/// The receiving server saw the message arrive, so its word settles what a
/// check made later cannot: signing keys are retired and DNS may be out of
/// reach. An ARC chain or a broken signature never softens a failure, since
/// anyone can add either.
///
/// Only a certain pass verifies and only a certain failure alarms: one made
/// here, or one the server reports while the policy it enforces is known
/// here. Two `From` fields alarm too, since no honest program writes them.
///
/// `shown` is the domain of the address the reader displays: a pass for
/// another domain says nothing about it.
fn assess(auth: &MessageAuthentication, shown: Option<&str>, impersonates: bool) -> Verdict {
    if impersonates || auth.dmarc.several_from {
        return Verdict::Suspicious;
    }
    // Several authors, or none: nobody can say whom a pass is about.
    let Some(author) = auth.dmarc.from_domain.as_deref() else {
        return Verdict::Unconfirmed;
    };
    let reported = auth
        .reported
        .iter()
        .find(|report| report.dmarc.is_some())
        .filter(|report| {
            report
                .dmarc_domain
                .as_deref()
                .is_some_and(|domain| domain.eq_ignore_ascii_case(author))
        })
        .and_then(|report| report.dmarc);
    let passed = match (auth.dmarc.result, reported) {
        // A signature checked here outweighs the server. An SPF result does
        // not: the server saw the connection it speaks of.
        (AuthVerdict::Pass, Some(AuthVerdict::Fail)) => {
            auth.dmarc.dkim_aligned && !auth.dmarc.unsigned_tail
        }
        (AuthVerdict::Pass, _) => !auth.dmarc.unsigned_tail,
        // The server may have passed a signature that leaves out the end of
        // the body.
        (_, Some(AuthVerdict::Pass)) => !auth.dkim.iter().any(|signature| signature.unsigned_tail),
        (AuthVerdict::Fail, _) | (AuthVerdict::TempError, Some(AuthVerdict::Fail)) => {
            return match auth.dmarc.effective_policy {
                Some(DmarcPolicy::Quarantine | DmarcPolicy::Reject) => Verdict::Suspicious,
                _ if auth.dmarc.result == AuthVerdict::TempError => Verdict::Unavailable,
                Some(DmarcPolicy::None) | None => Verdict::Unconfirmed,
            };
        }
        (AuthVerdict::TempError, _) => return Verdict::Unavailable,
        (AuthVerdict::None | AuthVerdict::Neutral | AuthVerdict::PermError, _) => false,
    };
    if passed && shown.is_none_or(|shown| shown.eq_ignore_ascii_case(author)) {
        Verdict::Verified
    } else {
        Verdict::Unconfirmed
    }
}

/// Whether DMARC failed, here or by the server's word on this author,
/// whatever the domain asks to be done about it.
fn failed_dmarc(auth: &MessageAuthentication) -> bool {
    let author = auth.dmarc.from_domain.as_deref();
    auth.dmarc.result == AuthVerdict::Fail
        || auth.reported.iter().any(|report| {
            report.dmarc == Some(AuthVerdict::Fail)
                && report.dmarc_domain.as_deref().is_none_or(|domain| {
                    author.is_none_or(|author| domain.eq_ignore_ascii_case(author))
                })
        })
}

/// The check of the message shown. It outlives the envelope, which is drawn
/// again whenever the message's summary changes.
#[derive(Clone, Copy)]
pub(super) struct Trust {
    store: Store,
    id: MessageId,
    address: Memo<Option<String>>,
    result: Resource<MessageAuthentication, Message>,
    identities: Resource<Vec<Identity>, Message>,
    verdict: Memo<Option<Verdict>>,
    cleared: Memo<bool>,
    failed: Memo<bool>,
    checking: Memo<bool>,
    protected: Memo<Option<Protected>>,
    impersonates: Memo<bool>,
    open: Signal<bool>,
    details: Signal<bool>,
    reporting: Signal<bool>,
}

impl Trust {
    /// Checks once the body is here, whose source the check reads; `received`
    /// is false in the folders of the person's own mail. A copy `account`
    /// sent itself has no mark in any other folder either: its address is
    /// one of the account's and no server received it. `reporting` opens the
    /// abuse report.
    pub(super) fn new(
        store: Store,
        id: MessageId,
        body: BodyHandle,
        address: Memo<Option<String>>,
        account: impl Fn() -> Option<AccountId> + 'static,
        received: impl Fn() -> bool + Copy + 'static,
        reporting: Signal<bool>,
    ) -> Self {
        let ready = computed(move || {
            received()
                && !body.loading()
                && body.with(|body| body.is_some_and(|body| body.id == id))
        });
        let result = resource(
            move || ready.get().then_some(id),
            move |id, _| async move { store.message_authentication(id).await },
        );
        let never_arrived =
            computed(move || result.with(|auth| auth.is_some_and(|auth| !auth.arrived)));
        let identities = resource(
            move || never_arrived.get().then_some(()),
            move |(), _| async move { store.identities().await },
        );
        let impersonates = computed(move || {
            body.with(|body| {
                body.and_then(|body| body.protected_headers.as_deref())
                    .is_some_and(|headers| headers.from_mismatch)
            })
        });
        let verdict = computed(move || {
            if !ready.get() {
                return None;
            }
            if impersonates.get() {
                return Some(Verdict::Suspicious);
            }
            if result.with_error(|error| error.is_some()) {
                return Some(Verdict::Unavailable);
            }
            if never_arrived.get() {
                if identities.with_error(|error| error.is_some()) {
                    return Some(Verdict::Unavailable);
                }
                let own = identities.with(|identities| {
                    let account = account();
                    address.with(|address| {
                        Some(identities?.iter().any(|identity| {
                            Some(identity.account) == account
                                && address.as_deref().is_some_and(|address| {
                                    identity.address.as_str().eq_ignore_ascii_case(address)
                                })
                        }))
                    })
                })?;
                if own {
                    return None;
                }
            }
            let shown = address.with(|address| author_domain(address.as_deref()?));
            result.with(|auth| auth.map(|auth| assess(auth, shown.as_deref(), false)))
        });
        let cleared = computed(move || match verdict.get() {
            Some(Verdict::Verified | Verdict::Unconfirmed) => true,
            Some(Verdict::Suspicious | Verdict::Unavailable) => false,
            // Mail of one's own gets no verdict; a check under way has none
            // yet.
            None => {
                !received()
                    || (ready.get()
                        && never_arrived.get()
                        && identities.with(|identities| identities.is_some()))
            }
        });
        let failed = computed(move || {
            matches!(
                verdict.get(),
                Some(Verdict::Unconfirmed | Verdict::Suspicious)
            ) && result.with(|auth| auth.is_some_and(failed_dmarc))
        });
        let checking = computed(move || match verdict.get() {
            // The person had it tried again.
            Some(Verdict::Unavailable) => result.loading() || identities.loading(),
            Some(Verdict::Verified | Verdict::Unconfirmed | Verdict::Suspicious) => false,
            None => !cleared.get(),
        });
        Self {
            store,
            id,
            address,
            result,
            identities,
            verdict,
            cleared,
            failed,
            checking,
            protected: protected(id, body),
            impersonates,
            open: signal(false),
            details: signal(false),
            reporting,
        }
    }

    pub(super) fn suspicious(self) -> bool {
        self.verdict.get() == Some(Verdict::Suspicious)
    }

    /// The check is over and gives no cause for alarm.
    pub(super) fn cleared(self) -> bool {
        self.cleared.get()
    }

    /// DMARC failed and nothing else verifies the sender, also where the
    /// domain asks for nothing to be done and the verdict stays quiet.
    pub(super) fn failed(self) -> bool {
        self.failed.get()
    }

    /// Whether what the person allowed the sender for good holds for this
    /// message. It waits for the check, and a failed one withholds it: anyone
    /// can write their address.
    pub(super) fn honors_permission(self) -> bool {
        self.cleared() && !self.failed()
    }

    /// The check is still under way: nothing is known of the sender yet,
    /// good or bad.
    pub(super) fn checking(self) -> bool {
        self.checking.get()
    }

    /// The domain the message claims to come from.
    fn domain(self) -> String {
        let domain = self
            .result
            .with(|auth| auth.and_then(|auth| auth.dmarc.from_domain.clone()))
            .or_else(|| {
                self.address
                    .with(|address| author_domain(address.as_deref()?))
            });
        domain.map_or_else(
            || nsh_core::t!("mail.reader.unknown_sender"),
            |domain| clean_invisible_text(&domain),
        )
    }

    /// Beside the sender's name; nothing until there is something to tell.
    pub(super) fn mark(self) -> impl IntoElement {
        let is_protected = computed(move || self.protected.with(Option::is_some));
        dynamic(move || {
            let verdict = self.verdict.get();
            let protected = is_protected.get();
            if verdict.is_none() && !protected {
                return None;
            }
            let suspicious = verdict == Some(Verdict::Suspicious);
            let first_action = element_ref();
            let trigger = trust_mark(
                verdict.map_or(Tone::Quiet, Verdict::tone),
                protected,
                verdict.map(Verdict::glyph),
                suspicious.then_some("mail.reader.trust.suspicious_label"),
                move || self.open.get(),
                move || {
                    let sender = verdict
                        .map(|verdict| nsh_core::t!(verdict.title(), domain = self.domain()));
                    let protected = self
                        .protected
                        .with(|protected| protected.as_ref().map(|protected| protected.title));
                    let parts: Vec<_> = sender
                        .into_iter()
                        .chain(protected.map(|title| tr(title)()))
                        .collect();
                    parts.join(" · ")
                },
            );
            let mark = person_popover(
                trigger,
                self.open,
                first_action,
                dynamic(move || Some(self.card(verdict, first_action))),
            );
            // The check ends long after the message shows.
            Some(if suspicious {
                warning(view().flex_shrink(0.0).child(mark)).into_element()
            } else {
                mark.into_element()
            })
        })
    }

    fn card(self, verdict: Option<Verdict>, first_action: ElementRef) -> AnyElement {
        scroll()
            .max_h(move || px((window().height.0 * 0.65).min(560.0)))
            .child(
                trust_card()
                    .test_id("reader-trust-card")
                    .child(verdict.map(|verdict| self.sender(verdict, first_action)))
                    .child(dynamic(move || {
                        let Protected { title, hint, facts } = self.protected.get()?;
                        Some(
                            view()
                                .gap_1()
                                .child(trust_summary(Tone::Quiet, Icon::Lock, tr(title), tr(hint)))
                                .children(facts.into_iter().map(fine_print)),
                        )
                    })),
            )
            .into_element()
    }

    /// What is known of the sender, and what can be done about it.
    fn sender(self, verdict: Verdict, first_action: ElementRef) -> View {
        let Self {
            result,
            identities,
            impersonates,
            open,
            details,
            reporting,
            ..
        } = self;
        let checking = move || result.loading() || identities.loading();
        let action = match verdict {
            Verdict::Suspicious => Some(
                ui::sized_button(
                    Variant::Outline,
                    ButtonSize::Sm,
                    tr("mail.reader.abuse.action"),
                )
                .self_start()
                .on_press(move || {
                    batch(|| {
                        open.set(false);
                        reporting.set(true);
                    });
                }),
            ),
            Verdict::Unavailable => Some(
                ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                    .self_start()
                    .disabled(checking)
                    .busy(checking)
                    .on_press(move || {
                        if untracked(|| identities.with_error(|error| error.is_some())) {
                            identities.refetch();
                        } else {
                            result.refetch();
                        }
                    }),
            ),
            Verdict::Verified | Verdict::Unconfirmed => None,
        };
        view()
            .gap_3()
            .child(trust_summary(
                verdict.tone(),
                verdict.glyph(),
                move || nsh_core::t!(verdict.title(), domain = self.domain()),
                move || {
                    if impersonates.get() {
                        nsh_core::t!("mail.reader.trust.mismatch_hint")
                    } else if result.with(|auth| auth.is_some_and(|auth| auth.dmarc.several_from)) {
                        nsh_core::t!("mail.reader.trust.several_from_hint")
                    } else {
                        nsh_core::t!(verdict.explanation(), domain = self.domain())
                    }
                },
            ))
            .child(action)
            .child(
                ui::disclosure_button(
                    tr("mail.reader.trust.details"),
                    tr("mail.reader.trust.details_hint"),
                    move || details.get(),
                )
                .element_ref(&first_action)
                .on_press(move || details.update(|open| *open = !*open)),
            )
            .child(when(move || details.get(), move || self.checks()))
    }

    fn checks(self) -> impl IntoElement {
        let Self {
            store, id, result, ..
        } = self;
        // Asked for only here: it may fetch the logo and its certificate.
        let logo = resource(
            move || Some(id),
            move |id, _| async move { store.message_logo(id).await },
        );
        view()
            .gap_2p5()
            .child(dynamic(move || {
                if let Some(error) = result.with_error(|error| error.cloned()) {
                    return Some(ui::inline_error(move || error.text()).into_element());
                }
                result.with(|auth| {
                    auth.map(|auth| view().gap_2p5().children(rows(auth)).into_element())
                })
            }))
            .child(dynamic(move || {
                if logo.with_error(|error| error.is_some()) {
                    return Some(check_row(
                        "BIMI",
                        tr("mail.reader.trust.result.temp_error"),
                        Vec::new(),
                    ));
                }
                logo.with(|logo| logo.map(|logo| bimi(logo.as_ref())))
            }))
            .child(fine_print(tr("mail.reader.trust.details_note")))
    }
}

fn rows(auth: &MessageAuthentication) -> Vec<View> {
    let mut rows = vec![spf(auth)];
    if auth.dkim.is_empty() {
        rows.push(check_row("DKIM", tr(result(AuthVerdict::None)), Vec::new()));
    }
    rows.extend(auth.dkim.iter().map(|signature| {
        let mut facts = vec![nsh_core::t!(
            "mail.reader.trust.fact.signed_by",
            domain = clean_invisible_text(&signature.domain),
            selector = clean_invisible_text(&signature.selector),
            algorithm = clean_invisible_text(&signature.algorithm)
        )];
        if signature.unsigned_tail {
            facts.push(nsh_core::t!("mail.reader.trust.fact.partial_body"));
        }
        facts.extend(signature.reason.as_deref().map(clean_invisible_text));
        check_row("DKIM", tr(result(signature.result)), facts)
    }));
    rows.push(dmarc(&auth.dmarc));
    // The server's own verdict, where it can differ from the one made here.
    rows.extend(auth.reported.iter().filter_map(|report| {
        Some(check_row(
            "DMARC",
            tr(result(report.dmarc?)),
            vec![reported_by(&report.authserv_id)],
        ))
    }));
    rows.push(arc(auth));
    rows
}

fn spf(auth: &MessageAuthentication) -> View {
    let reported = auth
        .reported
        .iter()
        .find_map(|report| Some((report.spf.as_ref()?, &report.authserv_id)));
    if let Some((spf, server)) = reported {
        let mut facts: Vec<_> = spf
            .domain
            .as_deref()
            .map(clean_invisible_text)
            .into_iter()
            .collect();
        facts.push(reported_by(server));
        return check_row("SPF", tr(spf_result(spf.result)), facts);
    }
    let Some(spf) = &auth.spf else {
        return check_row("SPF", tr(spf_result(SpfVerdict::None)), Vec::new());
    };
    let mut facts = vec![nsh_core::t!(
        "mail.reader.trust.fact.sent_from",
        domain = clean_invisible_text(&spf.domain),
        address = spf.client_ip.to_string()
    )];
    facts.extend(spf.explanation.as_deref().map(clean_invisible_text));
    check_row("SPF", tr(spf_result(spf.result)), facts)
}

fn dmarc(dmarc: &DmarcResult) -> View {
    let mut facts = Vec::new();
    let domain = dmarc.record_domain.as_ref().or(dmarc.from_domain.as_ref());
    facts.extend(domain.map(|domain| clean_invisible_text(domain)));
    facts.extend(dmarc.effective_policy.map(|policy| {
        nsh_core::t!(match policy {
            DmarcPolicy::None => "mail.reader.trust.fact.policy_none",
            DmarcPolicy::Quarantine => "mail.reader.trust.fact.policy_quarantine",
            DmarcPolicy::Reject => "mail.reader.trust.fact.policy_reject",
        })
    }));
    let aligned = match (dmarc.spf_aligned, dmarc.dkim_aligned) {
        (true, true) => Some("SPF, DKIM"),
        (true, false) => Some("SPF"),
        (false, true) => Some("DKIM"),
        (false, false) => None,
    };
    facts.extend(
        aligned.map(|checks| nsh_core::t!("mail.reader.trust.fact.aligned", checks = checks)),
    );
    facts.extend(dmarc.reason.as_deref().map(clean_invisible_text));
    check_row("DMARC", tr(result(dmarc.result)), facts)
}

fn arc(auth: &MessageAuthentication) -> View {
    let arc = &auth.arc;
    let mut facts = Vec::new();
    if !arc.sealers.is_empty() {
        facts.push(nsh_core::t!(
            "mail.reader.trust.fact.forwarded_by",
            domains = clean_invisible_text(&arc.sealers.join(", "))
        ));
    }
    facts.extend(arc.reason.as_deref().map(clean_invisible_text));
    check_row("ARC", tr(result(arc.result)), facts)
}

fn bimi(logo: Option<&SenderLogo>) -> View {
    let Some(logo) = logo else {
        return check_row("BIMI", tr("mail.reader.trust.bimi.none"), Vec::new());
    };
    let mut facts = vec![clean_invisible_text(&logo.domain)];
    facts.extend(logo.certificate.as_ref().map(|certificate| {
        nsh_core::t!(
            "mail.reader.trust.bimi.certificate",
            subject = clean_invisible_text(&certificate.subject),
            issuer = clean_invisible_text(&certificate.issuer)
        )
    }));
    let result = if logo.verified {
        "mail.reader.trust.bimi.verified"
    } else {
        "mail.reader.trust.bimi.self_declared"
    };
    check_row("BIMI", tr(result), facts)
}

fn reported_by(server: &str) -> String {
    nsh_core::t!(
        "mail.reader.trust.fact.reported_by",
        server = clean_invisible_text(server)
    )
}

fn result(verdict: AuthVerdict) -> &'static str {
    match verdict {
        AuthVerdict::None => "mail.reader.trust.result.none",
        AuthVerdict::Pass => "mail.reader.trust.result.pass",
        AuthVerdict::Fail => "mail.reader.trust.result.fail",
        AuthVerdict::Neutral => "mail.reader.trust.result.neutral",
        AuthVerdict::TempError => "mail.reader.trust.result.temp_error",
        AuthVerdict::PermError => "mail.reader.trust.result.perm_error",
    }
}

fn spf_result(verdict: SpfVerdict) -> &'static str {
    match verdict {
        SpfVerdict::None => "mail.reader.trust.result.none",
        SpfVerdict::Pass => "mail.reader.trust.result.pass",
        SpfVerdict::Fail => "mail.reader.trust.result.fail",
        SpfVerdict::SoftFail => "mail.reader.trust.result.soft_fail",
        SpfVerdict::Neutral => "mail.reader.trust.result.neutral",
        SpfVerdict::TempError => "mail.reader.trust.result.temp_error",
        SpfVerdict::PermError => "mail.reader.trust.result.perm_error",
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{
        ArcResult, DkimSignatureResult, DmarcAlignment, DmarcPsd, ReportedAuthentication,
    };

    use super::*;

    fn auth(
        result: AuthVerdict,
        policy: Option<DmarcPolicy>,
        reported: Option<AuthVerdict>,
    ) -> MessageAuthentication {
        MessageAuthentication {
            dkim: Vec::new(),
            arc: ArcResult {
                // A chain anyone can add must not soften a failure.
                result: AuthVerdict::Pass,
                instances: 1,
                failed_instance: None,
                reason: None,
                sealers: vec!["relay.example".to_owned()],
            },
            reported: vec![ReportedAuthentication {
                authserv_id: "mx.example.org".to_owned(),
                spf: None,
                dkim: Vec::new(),
                dmarc: reported,
                dmarc_domain: Some("example.org".to_owned()),
            }],
            dmarc: DmarcResult {
                result,
                reason: None,
                from_domain: Some("example.org".to_owned()),
                record_domain: None,
                policy,
                subdomain_policy: None,
                non_existent_subdomain_policy: None,
                psd: DmarcPsd::Unspecified,
                testing: false,
                organizational_domain: None,
                effective_policy: policy,
                percent: None,
                dkim_alignment: DmarcAlignment::Relaxed,
                spf_alignment: DmarcAlignment::Relaxed,
                dkim_aligned: result == AuthVerdict::Pass,
                spf_aligned: false,
                unsigned_tail: false,
                several_from: false,
            },
            spf: None,
            arrived: true,
        }
    }

    const SHOWN: Option<&str> = Some("example.org");

    /// Every local result against every report of the account's server.
    #[test]
    fn only_a_certain_pass_verifies_and_only_a_certain_failure_alarms() {
        use AuthVerdict::{Fail, Neutral, None as Nothing, Pass, PermError, TempError};
        use Verdict::{Suspicious, Unavailable, Unconfirmed, Verified};
        let none = Some(DmarcPolicy::None);
        let quarantine = Some(DmarcPolicy::Quarantine);
        let reject = Some(DmarcPolicy::Reject);
        let reports = [
            None,
            Some(Pass),
            Some(Fail),
            Some(TempError),
            Some(Nothing),
            Some(Neutral),
            Some(PermError),
        ];
        // One verdict per report, in the order above.
        for (result, policy, expected) in [
            (Pass, reject, [Verified; 7]),
            // The server saw the message before its key was retired.
            (
                Fail,
                reject,
                [
                    Suspicious, Verified, Suspicious, Suspicious, Suspicious, Suspicious,
                    Suspicious,
                ],
            ),
            (
                Fail,
                quarantine,
                [
                    Suspicious, Verified, Suspicious, Suspicious, Suspicious, Suspicious,
                    Suspicious,
                ],
            ),
            (Fail, none, verified_by_the_server_or(Unconfirmed)),
            (Fail, None, verified_by_the_server_or(Unconfirmed)),
            // DNS is out of reach here. The policy is unknown, so a reported
            // failure alarms nobody.
            (TempError, None, verified_by_the_server_or(Unavailable)),
            (TempError, none, verified_by_the_server_or(Unavailable)),
            // The policy is known, so the server's failure counts.
            (TempError, quarantine, failed_by_the_server_or(Unavailable)),
            (TempError, reject, failed_by_the_server_or(Unavailable)),
            // The domain withdrew its record after delivery.
            (Nothing, None, verified_by_the_server_or(Unconfirmed)),
            (Neutral, None, verified_by_the_server_or(Unconfirmed)),
            (PermError, None, verified_by_the_server_or(Unconfirmed)),
        ] {
            for (reported, expected) in reports.into_iter().zip(expected) {
                let auth = auth(result, policy, reported);
                assert_eq!(
                    assess(&auth, SHOWN, false),
                    expected,
                    "{result:?} {policy:?} {reported:?}"
                );
                assert_eq!(assess(&auth, SHOWN, true), Suspicious);
            }
        }
    }

    fn verified_by_the_server_or(other: Verdict) -> [Verdict; 7] {
        let mut verdicts = [other; 7];
        verdicts[1] = Verdict::Verified;
        verdicts
    }

    fn failed_by_the_server_or(other: Verdict) -> [Verdict; 7] {
        let mut verdicts = verified_by_the_server_or(other);
        verdicts[2] = Verdict::Suspicious;
        verdicts
    }

    #[test]
    fn a_pass_counts_only_for_the_one_author_shown() {
        use AuthVerdict::{Fail, None as Nothing, Pass, TempError};
        // The server passed another author, or does not say which.
        for named in [Some("example.net".to_owned()), None] {
            for (result, expected) in [
                (Nothing, Verdict::Unconfirmed),
                (TempError, Verdict::Unavailable),
                (Fail, Verdict::Suspicious),
            ] {
                let mut auth = auth(result, Some(DmarcPolicy::Reject), Some(Pass));
                auth.reported[0].dmarc_domain.clone_from(&named);
                assert_eq!(
                    assess(&auth, SHOWN, false),
                    expected,
                    "{named:?} {result:?}"
                );
            }
        }
        // A failure of another author is none of this one.
        let mut other = auth(TempError, Some(DmarcPolicy::Reject), Some(Fail));
        other.reported[0].dmarc_domain = Some("example.net".to_owned());
        assert_eq!(assess(&other, SHOWN, false), Verdict::Unavailable);
        // Several addresses in one `From` field: no single author domain.
        for reported in [None, Some(Pass), Some(Fail)] {
            let mut several = auth(Nothing, None, reported);
            several.dmarc.from_domain = None;
            assert_eq!(assess(&several, SHOWN, false), Verdict::Unconfirmed);
            // Several fields are a forgery, whatever the server says.
            several.dmarc.several_from = true;
            assert_eq!(assess(&several, SHOWN, false), Verdict::Suspicious);
        }
        // The reader shows someone else than the checks were made for.
        for reported in [None, Some(Pass)] {
            assert_eq!(
                assess(&auth(Pass, None, reported), Some("example.net"), false),
                Verdict::Unconfirmed
            );
        }
    }

    #[test]
    fn a_signature_that_leaves_out_the_end_of_the_body_verifies_nothing() {
        use AuthVerdict::{Fail, None as Nothing, Pass, TempError};
        let partial = DkimSignatureResult {
            domain: "example.org".to_owned(),
            selector: "s1".to_owned(),
            identity: None,
            algorithm: "rsa-sha256".to_owned(),
            result: Pass,
            reason: None,
            signed_headers: vec!["from".to_owned()],
            body_length_limited: true,
            unsigned_tail: true,
        };
        for reported in [None, Some(Pass), Some(Fail)] {
            let mut auth = auth(Pass, Some(DmarcPolicy::Reject), reported);
            auth.dkim.push(partial.clone());
            auth.dmarc.unsigned_tail = true;
            assert_eq!(assess(&auth, SHOWN, false), Verdict::Unconfirmed);
        }
        // Not even when only the server could still check it.
        for result in [Nothing, Fail, TempError] {
            let mut auth = auth(result, Some(DmarcPolicy::Reject), Some(Pass));
            auth.dkim.push(partial.clone());
            assert_eq!(assess(&auth, SHOWN, false), Verdict::Unconfirmed);
        }
    }

    #[test]
    fn an_spf_pass_made_here_yields_to_the_servers_failure() {
        let mut auth = auth(
            AuthVerdict::Pass,
            Some(DmarcPolicy::Reject),
            Some(AuthVerdict::Fail),
        );
        auth.dmarc.dkim_aligned = false;
        auth.dmarc.spf_aligned = true;
        assert_eq!(assess(&auth, SHOWN, false), Verdict::Unconfirmed);
    }
}
