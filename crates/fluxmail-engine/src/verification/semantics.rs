//! Context is local to each candidate. A receipt can mention a login code,
//! an order number and a phone number in three adjacent clauses.

use std::sync::LazyLock;

use regex::Regex;

use super::pattern;

static AUTH: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)验证码|驗證碼|校验码|动态(?:码|密码)|動態密碼|登录码|認証コード|確認コード|ワンタイムパスワード|認証番号|인증\s*(?:번호|코드)|",
        r"\b(?:OTP|passcode|to (?:sign in|log in|verify your account)|(?:one[ -]time|temporary) (?:password|passcode|code|pin)|(?:verification|authentication|confirmation|login|sign[ -]?in|security|access|2FA|reset) (?:code|pin))\b|",
        r"code (?:de (?:vérification|confirmation|sécurité|connexion)|d.authentification)|(?:bestätigungs|sicherheits|anmelde|verifizierungs)[ -]?code|",
        r"código de (?:verificación|verificação|confirmación|confirmação|acceso|acesso|seguridad|segurança)|codice di (?:verifica|sicurezza)|",
        r"код (?:подтверждения|проверки|для входа|безопасности)|رمز (?:التحقق|التأكيد|الدخول)|doğrulama kodu|kode verifikasi|mã xác minh"
    ))
});
/// Words that name a code without saying what it is for.
static LOOSE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)验证|驗證|口令|一次性密码|临时密码|コード|코드|رمز|",
        r"\b(?:codes?|pin|código|codice|код|kode|kodu|mã)\b"
    ))
});
static OTHER: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)订单|訂單|单号|物流|快递|编号|设备号|设备编号|金额|电话|手机尾号|邮编|优惠|折扣|兑换码|原验证码|旧验证码|已失效|已过期|",
        r"\b(?:order|invoice|parcel|tracking|shipment|reference|booking|account number|device id|amount|payment|telephone|phone|postal|zip|coupon|promo|discount|voucher|expired|(?:old|previous) (?:verification |security )?code)\b|",
        r"注文番号|電話番号|割引|注文コード|주문번호|할인|commande|facture|réduction|bestellnummer|rechnung|pedido|descuento|заказ|رقم الطلب"
    ))
});
/// What may stand between the words for a code and the code.
static COPULA: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?i)(?:[:：=]|\b(?:is|es|est|ist|é|è)|是|为|為|は|은|는)$"));
/// What follows a code that stands before the words for it.
static CALLED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(r"(?i)^\W*(?:(?:is your|es (?:tu|su)|est votre|ist (?:ihr|dein))\b|是[您你]的)")
});
static EXPIRY: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)有效期|有效至|分钟内有效|分鐘內有效|有効期限|分間有効|유효|expires? (?:in|at|on)|valid (?:for|until)|",
        r"expir[ae] (?:dans|en)|valable|gültig|caduca|действителен|صالح لمدة"
    ))
});
static TIMESTAMP: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(
        r"\b[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}:[0-9]{2}(?:Z|[+-][0-9]{2}:[0-9]{2})\b",
    )
});
static HISTORY: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)^(?:-+\s*(?:original message|forwarded message|原始邮件|转发邮件|原始郵件)|begin forwarded message:|",
        r"on .{1,300} wrote:|在.{1,300}写道[：:]|发件人[：:]|from:|送信者[：:]|von:|de :|__{4,}$)"
    ))
});

pub(super) fn history(line: &str) -> bool {
    line == "--" || HISTORY.as_ref().is_some_and(|re| re.is_match(line))
}

pub(super) fn auth(line: &str) -> bool {
    AUTH.as_ref().is_some_and(|re| re.is_match(line))
}

/// Whether a line shown on its own may be about a one-time code. A promo or
/// postal code is not, unless the line speaks of signing in as well.
pub(super) fn suggests_code(line: &str) -> bool {
    let has = |words: &Option<Regex>| words.as_ref().is_some_and(|re| re.is_match(line));
    auth(line) || (has(&LOOSE) && !has(&OTHER))
}

/// Whether the words right beside a value call it a code: `your code is …`,
/// `OTP: …`, `passcode …`, `… is your login code`. A clause that only speaks
/// of codes does not.
pub(super) fn labels(before: &str, after: &str) -> bool {
    let (left, right) = clauses(before, after);
    let left =
        left.trim_end_matches(|c: char| c.is_whitespace() || "\"'“„«‘(（[【「『*-–—".contains(c));
    let named = match COPULA.as_ref().and_then(|re| re.find(left)) {
        Some(copula) => suggests_code(left.get(..copula.start()).unwrap_or_default()),
        None => {
            let ends = |words: &Option<Regex>| {
                words
                    .as_ref()
                    .and_then(|re| re.find_iter(left).last())
                    .is_some_and(|found| {
                        // `to sign in` says what for, not what.
                        found.end() == left.len()
                            && !found.as_str().to_ascii_lowercase().starts_with("to ")
                    })
            };
            ends(&AUTH) || ends(&LOOSE)
        }
    };
    named || (CALLED.as_ref().is_some_and(|re| re.is_match(right)) && suggests_code(right))
}

/// The clause `before` ends with and the one `after` starts with.
fn clauses<'a>(before: &'a str, after: &'a str) -> (&'a str, &'a str) {
    let split = [',', ';', '!', '?', '.', '，', '。', '；', '！', '？', '、'];
    let before = before
        .get(before.ceil_char_boundary(before.len().saturating_sub(112))..)
        .unwrap_or_default();
    let after = after
        .get(..after.floor_char_boundary(112))
        .unwrap_or_default();
    (
        before.rsplit(split).next().unwrap_or_default(),
        after.split(split).next().unwrap_or_default(),
    )
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Context {
    pub auth: bool,
    pub other: bool,
    pub expiry: bool,
}

impl Context {
    pub fn read(text: &str) -> Self {
        Self {
            auth: auth(text),
            other: OTHER.as_ref().is_some_and(|re| re.is_match(text)),
            expiry: EXPIRY.as_ref().is_some_and(|re| re.is_match(text)),
        }
    }

    pub fn local(before: &str, after: &str) -> Self {
        let (left, right) = clauses(before, after);
        let left = Self::read(left);
        let right = Self::read(right);
        Self {
            auth: left.auth || right.auth,
            other: left.other || right.other,
            expiry: left.expiry || right.expiry,
        }
    }
}

/// Relative durations do not establish when the sender started the timer.
pub(super) fn deadline(line: &str) -> Option<i64> {
    let marker = EXPIRY.as_ref()?.find(line)?;
    let rest = line
        .get(marker.end()..)?
        .trim_start_matches([' ', ':', '：']);
    let time = TIMESTAMP.as_ref()?.find(rest)?;
    if time.start() != 0 {
        return None;
    }
    Some(time.as_str().parse::<jiff::Timestamp>().ok()?.as_second())
}
