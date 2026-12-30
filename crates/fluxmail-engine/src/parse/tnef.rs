//! Microsoft TNEF (`application/ms-tnef`, usually named `winmail.dat`): the
//! container Outlook and Exchange wrap the files of a message in when they
//! send it as Rich Text.
//!
//! The decoder reads what a client shows: the files, with their names, types
//! and content ids, and a plain-text or HTML body when the container carries
//! one. It reads the stream the way MS-OXTNEF describes it: attributes at
//! message level and per attachment, and the MAPI properties some of them
//! hold. A body that only exists as Rich Text (compressed RTF, MS-OXRTFCP)
//! is decompressed and read: HTML when the RTF encapsulates it, else its
//! text. An embedded message becomes a `message/rfc822` file, unless it is
//! nested too deep or too large to unpack: then its own TNEF stream is the
//! file. OLE objects are left alone: the container itself stays an
//! attachment, so nothing is lost.

use std::borrow::Cow;

use fluxmail_proto::Correspondent;
use fluxmail_rtf as rtf;

use super::{MAX_UNPACKED_FILES, charsets};
use crate::compose::{self, Outgoing, mime_type_for};

/// The first four bytes of every TNEF stream, little-endian.
const SIGNATURE: u32 = 0x223E_9F78;

const LEVEL_MESSAGE: u8 = 1;
const LEVEL_ATTACHMENT: u8 = 2;

// An attribute's id: its type in the high half, its number in the low half.
const ATT_BODY: u32 = 0x0002_800C;
const ATT_ATTACH_DATA: u32 = 0x0006_800F;
const ATT_ATTACH_TITLE: u32 = 0x0001_8010;
const ATT_ATTACH_RENDDATA: u32 = 0x0006_9002;
const ATT_MAPI_PROPS: u32 = 0x0006_9003;
const ATT_ATTACHMENT: u32 = 0x0006_9005;
const ATT_RECIP_TABLE: u32 = 0x0006_9004;
const ATT_SUBJECT: u32 = 0x0001_8004;
const ATT_OEM_CODEPAGE: u32 = 0x0006_9007;

// MAPI property types (low half of a property tag).
const PT_STRING8: u32 = 0x001E;
const PT_UNICODE: u32 = 0x001F;
const PT_BINARY: u32 = 0x0102;
const PT_OBJECT: u32 = 0x000D;
const PT_LONG: u32 = 0x0003;
const PT_SYSTIME: u32 = 0x0040;
const MULTI_VALUED: u32 = 0x1000;

// MAPI property ids.
const PR_SUBJECT: u32 = 0x0037;
const PR_CLIENT_SUBMIT_TIME: u32 = 0x0039;
const PR_SENT_REPRESENTING_NAME: u32 = 0x0042;
const PR_SENT_REPRESENTING_EMAIL_ADDRESS: u32 = 0x0065;
const PR_RECIPIENT_TYPE: u32 = 0x0C15;
const PR_SENDER_NAME: u32 = 0x0C1A;
const PR_SENDER_EMAIL_ADDRESS: u32 = 0x0C1F;
const PR_MESSAGE_DELIVERY_TIME: u32 = 0x0E06;
const PR_EMAIL_ADDRESS: u32 = 0x3003;
const PR_SMTP_ADDRESS: u32 = 0x39FE;
const PR_SENDER_SMTP_ADDRESS: u32 = 0x5D01;
const PR_SENT_REPRESENTING_SMTP_ADDRESS: u32 = 0x5D02;
const PR_INTERNET_MESSAGE_ID: u32 = 0x1035;
const PR_BODY: u32 = 0x1000;
const PR_RTF_COMPRESSED: u32 = 0x1009;
const PR_HTML: u32 = 0x1013;
const PR_DISPLAY_NAME: u32 = 0x3001;
const PR_ATTACH_DATA_BIN: u32 = 0x3701;
const PR_ATTACH_FILENAME: u32 = 0x3704;
const PR_ATTACH_METHOD: u32 = 0x3705;
const PR_ATTACH_LONG_FILENAME: u32 = 0x3707;
const PR_ATTACH_MIME_TAG: u32 = 0x370E;
const PR_ATTACH_CONTENT_ID: u32 = 0x3712;
const PR_INTERNET_CPID: u32 = 0x3FDE;

/// `PR_ATTACH_METHOD` of a file stored in the message.
const ATTACH_BY_VALUE: u32 = 1;
/// `PR_ATTACH_METHOD` of a message embedded in the message.
const ATTACH_EMBEDDED_MESSAGE: u32 = 5;
/// The class id that opens the object of an embedded message, ahead of its
/// TNEF stream.
const OBJECT_PREFIX: usize = 16;
/// `PR_RECIPIENT_TYPE` of a `Cc` recipient; 1 is `To`.
const RECIPIENT_CC: u32 = 2;
/// Seconds from 1601-01-01 (the epoch of a `FILETIME`) to 1970-01-01.
const FILETIME_TO_UNIX: u64 = 11_644_473_600;
/// The kind of an attachment's rendering data that stands for an OLE object.
const RENDERING_OLE: u16 = 2;

/// How many levels of embedded messages are unpacked. Each level encodes the
/// one below it again in base64, so the size grows with the power of the
/// depth, and each takes stack.
const MAX_EMBEDDED_DEPTH: u32 = 4;
/// How many bytes the messages built from one container may take together.
const MAX_EMBEDDED_BYTES: usize = 256 << 20;

/// What a TNEF stream holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Tnef<'a> {
    /// The plain-text body.
    pub text: Option<String>,
    /// The HTML body.
    pub html: Option<String>,
    /// The files, in the order the stream lists them.
    pub files: Vec<TnefFile<'a>>,
    /// What a message header says, for a message embedded in another.
    head: Head,
    /// The compressed Rich Text body.
    rtf: Option<&'a [u8]>,
}

/// The header of a message a TNEF stream describes.
#[derive(Debug, Default, PartialEq, Eq)]
struct Head {
    subject: Option<String>,
    sender_name: Option<String>,
    sender_address: Option<String>,
    represented_name: Option<String>,
    represented_address: Option<String>,
    sent: Option<i64>,
    delivered: Option<i64>,
    message_id: Option<String>,
    to: Vec<Correspondent>,
    cc: Vec<Correspondent>,
}

/// A file of a TNEF stream.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TnefFile<'a> {
    pub name: Option<String>,
    /// `type/subtype`, lowercase.
    pub mime_type: String,
    /// The content id, without angle brackets.
    pub content_id: Option<String>,
    pub data: Cow<'a, [u8]>,
}

/// Whether a part of this `type/subtype` and file name may be a TNEF stream.
pub(super) fn is_tnef_part(mime_type: &str, name: Option<&str>) -> bool {
    matches!(
        mime_type,
        "application/ms-tnef" | "application/x-ms-tnef" | "application/vnd.ms-tnef"
    ) || (mime_type == "application/octet-stream"
        && name.is_some_and(|name| name.eq_ignore_ascii_case("winmail.dat")))
}

/// Reads a TNEF stream; `None` when `data` is none. A stream that breaks off
/// gives what came before the break.
pub(super) fn decode(data: &[u8]) -> Option<Tnef<'_>> {
    let mut budget = MAX_EMBEDDED_BYTES;
    decode_within(data, MAX_EMBEDDED_DEPTH, &mut budget)
}

/// [`decode`], unpacking `depth` more levels of embedded messages into at most
/// `budget` bytes, which it lowers by what it used.
fn decode_within<'a>(data: &'a [u8], depth: u32, budget: &mut usize) -> Option<Tnef<'a>> {
    let mut reader = Reader { data, at: 0 };
    if reader.u32()? != SIGNATURE {
        return None;
    }
    reader.u16()?; // The key that ties attachments to the message.
    let page = oem_code_page(Reader {
        data,
        at: reader.at,
    });
    let mut html: Option<(u32, &[u8])> = None;
    let mut html_page = None;
    let mut tnef = Tnef::default();
    let mut pending: Option<Pending<'_>> = None;
    while let Some((level, id, value)) = attribute(&mut reader) {
        match (level, id) {
            (LEVEL_MESSAGE, ATT_BODY) => {
                if tnef.text.is_none() {
                    tnef.text = non_empty(eight_bit(value, page));
                }
            }
            (LEVEL_MESSAGE, ATT_SUBJECT) => {
                if tnef.head.subject.is_none() {
                    tnef.head.subject = non_empty(eight_bit(value, page));
                }
            }
            (LEVEL_MESSAGE, ATT_MAPI_PROPS) => {
                properties(value, |id, kind, bytes| match id {
                    PR_BODY if tnef.text.is_none() => {
                        tnef.text = non_empty(string(kind, bytes, page));
                    }
                    // Its code page may come after it.
                    PR_HTML if html.is_none() => html = Some((kind, bytes)),
                    PR_INTERNET_CPID if kind == PT_LONG => html_page = long(bytes),
                    PR_RTF_COMPRESSED if kind == PT_BINARY && tnef.rtf.is_none() => {
                        tnef.rtf = Some(bytes);
                    }
                    _ => tnef.head.property(id, kind, bytes, page),
                });
            }
            (LEVEL_MESSAGE, ATT_RECIP_TABLE) => recipients(value, &mut tnef.head, page),
            (LEVEL_ATTACHMENT, ATT_ATTACH_RENDDATA) => {
                finish(pending.take(), &mut tnef.files, depth, budget);
                pending = Some(Pending {
                    ole: value
                        .get(..2)
                        .and_then(|kind| kind.try_into().ok())
                        .is_some_and(|kind| u16::from_le_bytes(kind) == RENDERING_OLE),
                    ..Pending::default()
                });
            }
            (LEVEL_ATTACHMENT, ATT_ATTACH_DATA) => {
                if let Some(file) = &mut pending {
                    file.data = Some(value);
                }
            }
            (LEVEL_ATTACHMENT, ATT_ATTACH_TITLE) => {
                if let Some(file) = &mut pending {
                    file.title = non_empty(eight_bit(value, page));
                }
            }
            (LEVEL_ATTACHMENT, ATT_MAPI_PROPS | ATT_ATTACHMENT) => {
                if let Some(file) = &mut pending {
                    properties(value, |id, kind, bytes| {
                        file.property(id, kind, bytes, page)
                    });
                }
            }
            _ => {}
        }
    }
    finish(pending, &mut tnef.files, depth, budget);
    tnef.html = html.and_then(|(kind, bytes)| non_empty(string(kind, bytes, html_page.or(page))));
    tnef.read_rich_text();
    Some(tnef)
}

/// The code page of the 8-bit strings of the stream whose attributes
/// `reader` is at: the first number of its `attOemCodepage`, wherever that
/// stands.
fn oem_code_page(mut reader: Reader<'_>) -> Option<u32> {
    while let Some((level, id, value)) = attribute(&mut reader) {
        if (level, id) == (LEVEL_MESSAGE, ATT_OEM_CODEPAGE) {
            return long(value);
        }
    }
    None
}

/// The number a `PT_LONG` value starts with.
fn long(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?))
}

impl Tnef<'_> {
    /// Fills in the body the Rich Text property holds, when the stream has
    /// no better one: HTML if the RTF encapsulates it, else its text. A
    /// plain-text body the stream carries beside HTML stays.
    fn read_rich_text(&mut self) {
        let Some(compressed) = self.rtf else {
            return;
        };
        if self.html.is_some() {
            return;
        }
        let Some(shown) =
            rtf::decompress(compressed).and_then(|rtf| rtf::body(&rtf, charsets::decode_code_page))
        else {
            return;
        };
        match shown {
            rtf::Body::Html(html) => self.html = Some(html),
            rtf::Body::Text(text) if self.text.is_none() => self.text = Some(text),
            rtf::Body::Text(_) => {}
        }
    }
}

impl Head {
    fn property(&mut self, id: u32, kind: u32, bytes: &[u8], page: Option<u32>) {
        let text =
            |kind, bytes| non_empty(string(kind, bytes, page)).map(|text| text.trim().to_owned());
        match id {
            PR_SUBJECT => self.subject = text(kind, bytes),
            PR_SENDER_NAME => self.sender_name = text(kind, bytes),
            PR_SENDER_SMTP_ADDRESS => self.sender_address = text(kind, bytes),
            PR_SENDER_EMAIL_ADDRESS if self.sender_address.is_none() => {
                self.sender_address = text(kind, bytes).filter(|address| address.contains('@'));
            }
            PR_SENT_REPRESENTING_NAME => self.represented_name = text(kind, bytes),
            PR_SENT_REPRESENTING_SMTP_ADDRESS => self.represented_address = text(kind, bytes),
            PR_SENT_REPRESENTING_EMAIL_ADDRESS if self.represented_address.is_none() => {
                self.represented_address =
                    text(kind, bytes).filter(|address| address.contains('@'));
            }
            PR_INTERNET_MESSAGE_ID => self.message_id = text(kind, bytes),
            PR_CLIENT_SUBMIT_TIME if kind == PT_SYSTIME => self.sent = unix_time(bytes),
            PR_MESSAGE_DELIVERY_TIME if kind == PT_SYSTIME => self.delivered = unix_time(bytes),
            _ => {}
        }
    }
}

/// The Unix time of a `FILETIME`: 100 ns ticks since 1601-01-01.
fn unix_time(bytes: &[u8]) -> Option<i64> {
    let ticks = u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
    i64::try_from((ticks / 10_000_000).checked_sub(FILETIME_TO_UNIX)?).ok()
}

/// The rows of a recipient table (`attRecipTable`): the recipients of an
/// embedded message, with an address each.
fn recipients(data: &[u8], head: &mut Head, page: Option<u32>) {
    let mut reader = Reader { data, at: 0 };
    let Some(rows) = reader.u32() else {
        return;
    };
    for _ in 0..rows {
        let Some(count) = reader.u32() else {
            return;
        };
        let mut name = None;
        let mut address = None;
        let mut email = None;
        let mut kind = 1;
        for _ in 0..count {
            let read = property(&mut reader, &mut |id, value_kind, bytes| match id {
                PR_RECIPIENT_TYPE if value_kind == PT_LONG => kind = long(bytes).unwrap_or(1),
                PR_DISPLAY_NAME => name = non_empty(string(value_kind, bytes, page)),
                PR_SMTP_ADDRESS => address = non_empty(string(value_kind, bytes, page)),
                PR_EMAIL_ADDRESS => {
                    email = non_empty(string(value_kind, bytes, page))
                        .filter(|address| address.contains('@'));
                }
                _ => {}
            });
            if read.is_none() {
                return;
            }
        }
        let Some(address) = address.or(email) else {
            continue;
        };
        let person = Correspondent {
            name: name
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty()),
            address: address.trim().to_owned(),
        };
        if kind == RECIPIENT_CC {
            head.cc.push(person);
        } else {
            head.to.push(person);
        }
    }
}

/// What an embedded-message attachment gives.
enum Embedded<'a> {
    /// The message, written as an RFC 5322 message.
    Message(Vec<u8>),
    /// Its TNEF stream as it came: the message is nested too deep or is too
    /// large to unpack.
    Container(&'a [u8]),
}

/// The message an embedded-message attachment holds: its object is the class
/// id of the message and then a TNEF stream of its own.
fn embedded_message<'a>(object: &'a [u8], depth: u32, budget: &mut usize) -> Option<Embedded<'a>> {
    let stream = object.get(OBJECT_PREFIX..)?;
    let Some(depth) = depth.checked_sub(1) else {
        return stream
            .starts_with(&SIGNATURE.to_le_bytes())
            .then_some(Embedded::Container(stream));
    };
    let inner = decode_within(stream, depth, budget)?;
    let content = inner
        .files
        .iter()
        .map(|file| file.data.len())
        .chain([&inner.text, &inner.html].map(|text| text.as_ref().map_or(0, String::len)))
        .fold(0, usize::saturating_add);
    // Checked before the message is built: base64 with its line breaks takes
    // 1.37 times the content.
    let Some(left) = budget.checked_sub(content.saturating_add(content / 2)) else {
        return Some(Embedded::Container(stream));
    };
    *budget = left;
    let head = &inner.head;
    let sender_name = head
        .sender_name
        .clone()
        .or_else(|| head.represented_name.clone());
    let sender_address = head
        .sender_address
        .clone()
        .or_else(|| head.represented_address.clone());
    let from = match (sender_name, sender_address) {
        (name, Some(address)) => Correspondent { name, address },
        // The address of an Exchange user is not known outside it.
        (Some(name), None) => Correspondent {
            name: Some(name),
            address: "unknown@invalid".to_owned(),
        },
        (None, None) => Correspondent {
            name: None,
            address: "unknown@invalid".to_owned(),
        },
    };
    let files: Vec<compose::File<'_>> = inner
        .files
        .iter()
        .map(|file| compose::File {
            name: file.name.clone().unwrap_or_default(),
            mime_type: file.mime_type.clone(),
            content_id: file.content_id.clone(),
            data: &file.data,
        })
        .collect();
    let text = inner.text.clone();
    let html = inner.html.clone();
    let message_id = head
        .message_id
        .as_deref()
        .map(|id| id.trim().trim_matches(['<', '>']).to_owned())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| compose::new_message_id(&from.address));
    let outgoing = Outgoing {
        from,
        reply_to: None,
        to: head.to.clone(),
        cc: head.cc.clone(),
        bcc: Vec::new(),
        subject: head.subject.clone().unwrap_or_default(),
        text: text.or_else(|| html.is_none().then(String::new)),
        html,
        files,
        reply: None,
        date: head.sent.or(head.delivered).unwrap_or_default(),
        message_id,
        request_receipt: false,
        autocrypt: None,
        priority: None,
        sensitivity: None,
        headers: Vec::new(),
        calendar: None,
    };
    Some(Embedded::Message(compose::build(&outgoing)))
}

/// An attachment while its attributes are read.
#[derive(Default)]
struct Pending<'a> {
    data: Option<&'a [u8]>,
    title: Option<String>,
    long_name: Option<String>,
    short_name: Option<String>,
    display_name: Option<String>,
    mime_type: Option<String>,
    content_id: Option<String>,
    method: Option<u32>,
    /// The object of an embedded message.
    object: Option<&'a [u8]>,
    ole: bool,
}

impl<'a> Pending<'a> {
    fn property(&mut self, id: u32, kind: u32, bytes: &'a [u8], page: Option<u32>) {
        match id {
            PR_ATTACH_LONG_FILENAME => self.long_name = non_empty(string(kind, bytes, page)),
            PR_ATTACH_FILENAME => self.short_name = non_empty(string(kind, bytes, page)),
            PR_DISPLAY_NAME => self.display_name = non_empty(string(kind, bytes, page)),
            PR_ATTACH_MIME_TAG => self.mime_type = non_empty(string(kind, bytes, page)),
            PR_ATTACH_CONTENT_ID => self.content_id = non_empty(string(kind, bytes, page)),
            PR_ATTACH_METHOD if kind == PT_LONG => self.method = long(bytes),
            PR_ATTACH_DATA_BIN if kind == PT_BINARY && self.data.is_none() => {
                self.data = Some(bytes);
            }
            PR_ATTACH_DATA_BIN if kind == PT_OBJECT && self.object.is_none() => {
                self.object = Some(bytes);
            }
            _ => {}
        }
    }
}

/// Adds the file `pending` describes to `files`: a file stored in the message
/// or an embedded message, not an OLE object. `depth` and `budget` are those of
/// [`decode_within`].
fn finish<'a>(
    pending: Option<Pending<'a>>,
    files: &mut Vec<TnefFile<'a>>,
    depth: u32,
    budget: &mut usize,
) {
    let Some(pending) = pending else {
        return;
    };
    // What is past the limit stays in the container, which is kept.
    if pending.ole || files.len() >= MAX_UNPACKED_FILES {
        return;
    }
    let embedded = pending.method == Some(ATTACH_EMBEDDED_MESSAGE);
    if pending
        .method
        .is_some_and(|method| method != ATTACH_BY_VALUE && !embedded)
    {
        return;
    }
    let (data, extension, declared) = if embedded {
        match pending
            .object
            .and_then(|object| embedded_message(object, depth, budget))
        {
            Some(Embedded::Message(message)) => (
                Cow::Owned(message),
                ".eml",
                Some("message/rfc822".to_owned()),
            ),
            // The name and type a TNEF container is known by: opening the
            // message it is in unpacks the next levels.
            Some(Embedded::Container(stream)) => {
                files.push(TnefFile {
                    name: Some("winmail.dat".to_owned()),
                    mime_type: "application/ms-tnef".to_owned(),
                    content_id: None,
                    data: Cow::Borrowed(stream),
                });
                return;
            }
            None => return,
        }
    } else {
        match pending.data {
            Some(data) => (Cow::Borrowed(data), "", pending.mime_type),
            None => return,
        }
    };
    let name = [
        pending.long_name,
        pending.title,
        pending.short_name,
        pending.display_name,
    ]
    .into_iter()
    .flatten()
    .map(|name| name.trim().to_owned())
    .find(|name| !name.is_empty())
    .map(|name| {
        if name.to_ascii_lowercase().ends_with(extension) {
            name
        } else {
            format!("{name}{extension}")
        }
    });
    let declared = declared
        .map(|kind| kind.trim().to_ascii_lowercase())
        .filter(|kind| {
            kind.split_once('/')
                .is_some_and(|(media, sub)| !media.is_empty() && !sub.is_empty())
        });
    let mime_type = declared.unwrap_or_else(|| {
        name.as_deref()
            .map_or("application/octet-stream", mime_type_for)
            .to_owned()
    });
    let content_id = pending
        .content_id
        .map(|id| id.trim().trim_matches(['<', '>']).to_owned())
        .filter(|id| !id.is_empty());
    files.push(TnefFile {
        name,
        mime_type,
        content_id,
        data,
    });
}

/// One attribute: its level, its id and its value. The checksum that follows
/// it is skipped: a damaged value is no worse than a damaged file.
fn attribute<'a>(reader: &mut Reader<'a>) -> Option<(u8, u32, &'a [u8])> {
    let level = reader.u8()?;
    let id = reader.u32()?;
    let length = usize::try_from(reader.u32()?).ok()?;
    let value = reader.take(length)?;
    reader.u16()?;
    Some((level, id, value))
}

/// Calls `visit` with the id, the type and the first value of each MAPI
/// property in `data` (the value of an `attMAPIProps` or `attAttachment`
/// attribute) until the data ends or holds what cannot be read.
fn properties<'a>(data: &'a [u8], mut visit: impl FnMut(u32, u32, &'a [u8])) {
    let mut reader = Reader { data, at: 0 };
    let Some(count) = reader.u32() else {
        return;
    };
    for _ in 0..count {
        if property(&mut reader, &mut visit).is_none() {
            return;
        }
    }
}

fn property<'a>(reader: &mut Reader<'a>, visit: &mut impl FnMut(u32, u32, &'a [u8])) -> Option<()> {
    let tag = reader.u32()?;
    let id = tag >> 16;
    let mut kind = tag & 0xFFFF;
    let multi = kind & MULTI_VALUED != 0;
    kind &= !MULTI_VALUED;
    if id >= 0x8000 {
        // A named property: a GUID and a number or a name.
        reader.take(16)?;
        if reader.u32()? == 0 {
            reader.u32()?;
        } else {
            let length = usize::try_from(reader.u32()?).ok()?;
            reader.take(padded(length)?)?;
        }
    }
    let variable = matches!(kind, PT_STRING8 | PT_UNICODE | PT_BINARY | PT_OBJECT);
    let count = if multi || variable { reader.u32()? } else { 1 };
    for index in 0..count {
        let value = if variable {
            let length = usize::try_from(reader.u32()?).ok()?;
            let value = reader.take(length)?;
            reader.take(padded(length)? - length)?;
            value
        } else {
            reader.take(fixed_size(kind)?)?
        };
        if index == 0 && !multi {
            visit(id, kind, value);
        }
    }
    Some(())
}

/// The bytes a value of a fixed-size type takes, padded to four.
fn fixed_size(kind: u32) -> Option<usize> {
    match kind {
        // PT_SHORT, PT_LONG, PT_FLOAT, PT_ERROR, PT_BOOLEAN.
        0x0002 | 0x0003 | 0x0004 | 0x000A | 0x000B => Some(4),
        // PT_DOUBLE, PT_CURRENCY, PT_APPTIME, PT_I8, PT_SYSTIME.
        0x0005..=0x0007 | 0x0014 | 0x0040 => Some(8),
        // PT_CLSID.
        0x0048 => Some(16),
        _ => None,
    }
}

/// `length` rounded up to a multiple of four.
fn padded(length: usize) -> Option<usize> {
    length.checked_add(3).map(|sum| sum & !3)
}

/// The text of a string property of type `kind`; `page` is the code page of
/// one in 8 bits.
fn string(kind: u32, bytes: &[u8], page: Option<u32>) -> String {
    match kind {
        PT_UNICODE => {
            let (pairs, _) = bytes.as_chunks::<2>();
            let units = pairs.iter().map(|pair| u16::from_le_bytes(*pair));
            char::decode_utf16(units)
                .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect::<String>()
                .trim_end_matches('\0')
                .to_owned()
        }
        PT_STRING8 | PT_BINARY => eight_bit(bytes, page),
        _ => String::new(),
    }
}

/// Text in the 8-bit code page `page`, but UTF-8 when it is valid UTF-8: some
/// producers write UTF-8 under any code page. The terminating NULs are removed.
fn eight_bit(bytes: &[u8], page: Option<u32>) -> String {
    let bytes = bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(&[][..], |last| bytes.get(..=last).unwrap_or_default());
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => charsets::decode_code_page(page, bytes),
    }
}

fn non_empty(text: String) -> Option<String> {
    (!text.trim().is_empty()).then_some(text)
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(length)?;
        let bytes = self.data.get(self.at..end)?;
        self.at = end;
        Some(bytes)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

#[cfg(test)]
pub(crate) mod build {
    use super::*;

    /// An attribute as the stream writes it: level, id, length, value and the
    /// sum of the value's bytes.
    pub(crate) fn attribute_bytes(level: u8, id: u32, value: &[u8]) -> Vec<u8> {
        let mut out = vec![level];
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&u32::try_from(value.len()).unwrap().to_le_bytes());
        out.extend_from_slice(value);
        let sum = value
            .iter()
            .fold(0_u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
        out.extend_from_slice(&sum.to_le_bytes());
        out
    }

    fn unicode(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn pad(bytes: &mut Vec<u8>) {
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
    }

    /// A MAPI property block: counted properties, each a tag and its value.
    pub(crate) enum Prop<'a> {
        Unicode(u32, &'a str),
        Text(u32, &'a str),
        Long(u32, u32),
        Binary(u32, &'a [u8]),
        Object(u32, &'a [u8]),
        /// A time, in seconds since the Unix epoch.
        Time(u32, u64),
    }

    pub(crate) fn mapi(props: &[Prop<'_>]) -> Vec<u8> {
        let mut out = u32::try_from(props.len()).unwrap().to_le_bytes().to_vec();
        for prop in props {
            let (tag, value): (u32, Vec<u8>) = match prop {
                Prop::Unicode(id, text) => ((id << 16) | PT_UNICODE, unicode(text)),
                Prop::Text(id, text) => ((id << 16) | PT_STRING8, {
                    let mut bytes = text.as_bytes().to_vec();
                    bytes.push(0);
                    bytes
                }),
                Prop::Binary(id, bytes) => ((id << 16) | PT_BINARY, bytes.to_vec()),
                Prop::Object(id, bytes) => ((id << 16) | PT_OBJECT, bytes.to_vec()),
                Prop::Time(id, seconds) => {
                    out.extend_from_slice(&((id << 16) | PT_SYSTIME).to_le_bytes());
                    let ticks = (seconds + FILETIME_TO_UNIX) * 10_000_000;
                    out.extend_from_slice(&ticks.to_le_bytes());
                    continue;
                }
                Prop::Long(id, number) => {
                    out.extend_from_slice(&((id << 16) | PT_LONG).to_le_bytes());
                    out.extend_from_slice(&number.to_le_bytes());
                    continue;
                }
            };
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&1_u32.to_le_bytes());
            out.extend_from_slice(&u32::try_from(value.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&value);
            pad(&mut out);
        }
        out
    }

    pub(crate) fn stream(attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut out = SIGNATURE.to_le_bytes().to_vec();
        out.extend_from_slice(&0x1234_u16.to_le_bytes());
        for attribute in attributes {
            out.extend_from_slice(attribute);
        }
        out
    }

    /// The attributes of one attachment as Outlook writes them: rendering
    /// data, content, the 8.3 title and the MAPI properties.
    pub(crate) fn file_attributes(title: &str, data: &[u8], props: &[Prop<'_>]) -> Vec<Vec<u8>> {
        let mut rendering = 1_u16.to_le_bytes().to_vec();
        rendering.extend_from_slice(&u32::MAX.to_le_bytes());
        rendering.extend_from_slice(&[0; 8]);
        let mut title = title.as_bytes().to_vec();
        title.push(0);
        vec![
            attribute_bytes(LEVEL_ATTACHMENT, ATT_ATTACH_RENDDATA, &rendering),
            attribute_bytes(LEVEL_ATTACHMENT, ATT_ATTACH_DATA, data),
            attribute_bytes(LEVEL_ATTACHMENT, ATT_ATTACH_TITLE, &title),
            attribute_bytes(LEVEL_ATTACHMENT, ATT_ATTACHMENT, &mapi(props)),
        ]
    }

    /// A stream as Outlook writes it for a message: the replacement `body`
    /// of the Rich Text body, an `html` body, and the `files` as name,
    /// content and content id.
    pub(crate) fn outlook(
        body: Option<&str>,
        html: Option<&str>,
        files: &[(&str, &[u8], Option<&str>)],
    ) -> Vec<u8> {
        let mut attributes = vec![
            attribute_bytes(LEVEL_MESSAGE, 0x0008_9006, &0x0001_0000_u32.to_le_bytes()),
            attribute_bytes(LEVEL_MESSAGE, 0x0006_9007, &[0xE4, 0x04, 0, 0, 0, 0, 0, 0]),
            attribute_bytes(LEVEL_MESSAGE, 0x0007_8008, b"IPM.Microsoft Mail.Note\0"),
        ];
        if let Some(body) = body {
            let mut bytes = body.as_bytes().to_vec();
            bytes.push(0);
            attributes.push(attribute_bytes(LEVEL_MESSAGE, ATT_BODY, &bytes));
        }
        if let Some(html) = html {
            attributes.push(attribute_bytes(
                LEVEL_MESSAGE,
                ATT_MAPI_PROPS,
                &mapi(&[Prop::Binary(PR_HTML, html.as_bytes())]),
            ));
        }
        for (name, data, content_id) in files {
            let mut props = vec![
                Prop::Long(PR_ATTACH_METHOD, 1),
                Prop::Unicode(PR_ATTACH_LONG_FILENAME, name),
                Prop::Text(PR_ATTACH_FILENAME, "ATTACH~1.DAT"),
            ];
            if let Some(id) = content_id {
                props.push(Prop::Text(PR_ATTACH_CONTENT_ID, id));
            }
            attributes.extend(file_attributes("ATTACH~1.DAT", data, &props));
        }
        stream(&attributes)
    }
}

#[cfg(test)]
mod tests {
    use super::build::*;
    use super::*;

    #[test]
    fn files_come_with_their_long_names_types_and_content_ids() {
        let pdf = b"%PDF-1.7 report".to_vec();
        let png: Vec<u8> = (0..=255).collect();
        let mut attributes = vec![
            // attTnefVersion and attOemCodepage open every stream Outlook writes.
            attribute_bytes(LEVEL_MESSAGE, 0x0008_9006, &0x0001_0000_u32.to_le_bytes()),
            attribute_bytes(LEVEL_MESSAGE, 0x0006_9007, &[0xE4, 0x04, 0, 0, 0, 0, 0, 0]),
            attribute_bytes(LEVEL_MESSAGE, 0x0007_8008, b"IPM.Microsoft Mail.Note\0"),
        ];
        attributes.extend(file_attributes(
            "QUARTE~1.PDF",
            &pdf,
            &[
                Prop::Long(PR_ATTACH_METHOD, 1),
                Prop::Unicode(PR_ATTACH_LONG_FILENAME, "Quarterly report – Q3.pdf"),
                Prop::Text(PR_ATTACH_FILENAME, "QUARTE~1.PDF"),
                Prop::Text(PR_ATTACH_MIME_TAG, "Application/PDF"),
            ],
        ));
        attributes.extend(file_attributes(
            "logo.png",
            &png,
            &[
                Prop::Long(PR_ATTACH_METHOD, 1),
                Prop::Text(PR_ATTACH_CONTENT_ID, "<logo@example.com>"),
            ],
        ));
        let bytes = stream(&attributes);
        let tnef = decode(&bytes).unwrap();
        assert_eq!(tnef.text, None);
        assert_eq!(
            tnef.files,
            [
                TnefFile {
                    name: Some("Quarterly report – Q3.pdf".to_owned()),
                    mime_type: "application/pdf".to_owned(),
                    content_id: None,
                    data: Cow::Borrowed(&pdf[..]),
                },
                TnefFile {
                    name: Some("logo.png".to_owned()),
                    mime_type: "image/png".to_owned(),
                    content_id: Some("logo@example.com".to_owned()),
                    data: Cow::Borrowed(&png[..]),
                },
            ]
        );
    }

    #[test]
    fn the_body_comes_from_the_message_attributes_and_properties() {
        let bytes = stream(&[attribute_bytes(
            LEVEL_MESSAGE,
            ATT_BODY,
            b"Caf\xE9 menu\r\n\0",
        )]);
        let plain = decode(&bytes).unwrap();
        assert_eq!(plain.text.as_deref(), Some("Café menu\r\n"));

        let bytes = stream(&[attribute_bytes(
            LEVEL_MESSAGE,
            ATT_MAPI_PROPS,
            &mapi(&[
                Prop::Long(0x0E07, 3),
                Prop::Unicode(PR_BODY, "Hello 世界"),
                Prop::Binary(PR_HTML, b"<p>Hello</p>"),
            ]),
        )]);
        let props = decode(&bytes).unwrap();
        assert_eq!(props.text.as_deref(), Some("Hello 世界"));
        assert_eq!(props.html.as_deref(), Some("<p>Hello</p>"));
    }

    #[test]
    fn embedded_messages_ole_objects_and_empty_attachments_are_not_files() {
        let mut attributes = Vec::new();
        attributes.extend(file_attributes(
            "FWD.MSG",
            b"nested",
            &[Prop::Long(PR_ATTACH_METHOD, 5)],
        ));
        let mut ole = file_attributes("OBJ", b"ole", &[]);
        ole[0] = attribute_bytes(
            LEVEL_ATTACHMENT,
            ATT_ATTACH_RENDDATA,
            &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        attributes.extend(ole);
        // Rendering data without content.
        attributes.push(attribute_bytes(
            LEVEL_ATTACHMENT,
            ATT_ATTACH_RENDDATA,
            &[1, 0],
        ));
        attributes.extend(file_attributes("keep.txt", b"kept", &[]));
        let bytes = stream(&attributes);
        let tnef = decode(&bytes).unwrap();
        let names: Vec<_> = tnef.files.iter().map(|file| file.name.as_deref()).collect();
        assert_eq!(names, [Some("keep.txt")]);
        assert_eq!(tnef.files[0].mime_type, "text/plain");
    }

    #[test]
    fn data_held_in_the_mapi_properties_is_a_file_too() {
        let attributes = vec![
            attribute_bytes(LEVEL_ATTACHMENT, ATT_ATTACH_RENDDATA, &[1, 0]),
            attribute_bytes(
                LEVEL_ATTACHMENT,
                ATT_ATTACHMENT,
                &mapi(&[
                    Prop::Unicode(PR_ATTACH_LONG_FILENAME, "notes.txt"),
                    Prop::Binary(PR_ATTACH_DATA_BIN, b"inside"),
                ]),
            ),
        ];
        let bytes = stream(&attributes);
        let tnef = decode(&bytes).unwrap();
        assert_eq!(tnef.files.len(), 1);
        assert_eq!(tnef.files[0].data, &b"inside"[..]);
        assert_eq!(tnef.files[0].name.as_deref(), Some("notes.txt"));
    }

    /// `rtf` in the container of a compressed body, stored as it is.
    fn rtf_stream(rtf: &[u8]) -> Vec<u8> {
        let size = u32::try_from(rtf.len()).unwrap();
        let mut stream = (size + 12).to_le_bytes().to_vec();
        stream.extend(size.to_le_bytes());
        stream.extend(b"MELA");
        stream.extend(0_u32.to_le_bytes());
        stream.extend(rtf);
        stream
    }

    #[test]
    fn a_body_that_is_only_compressed_rtf_is_read() {
        let plain = rtf_stream(
            br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0 Arial;}}\pard Quarterly numbers\par See you}",
        );
        let bytes = stream(&[attribute_bytes(
            LEVEL_MESSAGE,
            ATT_MAPI_PROPS,
            &mapi(&[Prop::Binary(PR_RTF_COMPRESSED, &plain)]),
        )]);
        let tnef = decode(&bytes).unwrap();
        assert_eq!(
            tnef.text.as_deref(),
            Some(
                "Quarterly numbers
See you"
            )
        );
        assert_eq!(tnef.html, None);

        let encapsulated =
            rtf_stream(br"{\rtf1\ansi\fromhtml1 {\*\htmltag64 <p>}Hi{\*\htmltag72 </p>}}");
        let bytes = stream(&[attribute_bytes(
            LEVEL_MESSAGE,
            ATT_MAPI_PROPS,
            &mapi(&[Prop::Binary(PR_RTF_COMPRESSED, &encapsulated)]),
        )]);
        let tnef = decode(&bytes).unwrap();
        assert_eq!(tnef.html.as_deref(), Some("<p>Hi</p>"));
        assert_eq!(tnef.text, None);
    }

    #[test]
    fn a_body_the_stream_already_has_is_not_replaced_by_its_rtf() {
        let rtf = rtf_stream(br"{\rtf1\ansi Rich words}");
        let bytes = stream(&[
            attribute_bytes(LEVEL_MESSAGE, ATT_BODY, b"Plain words\0"),
            attribute_bytes(
                LEVEL_MESSAGE,
                ATT_MAPI_PROPS,
                &mapi(&[Prop::Binary(PR_RTF_COMPRESSED, &rtf)]),
            ),
        ]);
        assert_eq!(decode(&bytes).unwrap().text.as_deref(), Some("Plain words"));
    }

    /// The object of an embedded message: a class id and the message's own
    /// TNEF stream.
    fn embedded_object() -> Vec<u8> {
        let mut inner = vec![attribute_bytes(
            LEVEL_MESSAGE,
            ATT_MAPI_PROPS,
            &mapi(&[
                Prop::Unicode(PR_SUBJECT, "Inner subject"),
                Prop::Unicode(PR_SENDER_NAME, "Eve"),
                Prop::Text(PR_SENDER_SMTP_ADDRESS, "eve@example.com"),
                Prop::Unicode(PR_BODY, "Inner body"),
                Prop::Time(PR_CLIENT_SUBMIT_TIME, 1_764_547_200),
            ]),
        )];
        inner.extend(file_attributes(
            "note.txt",
            b"inner file",
            &[Prop::Long(PR_ATTACH_METHOD, 1)],
        ));
        let mut object = vec![0_u8; OBJECT_PREFIX];
        object.extend(stream(&inner));
        object
    }

    #[test]
    fn an_embedded_message_is_a_rfc822_file() {
        let object = embedded_object();
        let bytes = stream(&file_attributes(
            "FWD.MSG",
            b"",
            &[
                Prop::Long(PR_ATTACH_METHOD, ATTACH_EMBEDDED_MESSAGE),
                Prop::Unicode(PR_ATTACH_LONG_FILENAME, "Inner subject"),
                Prop::Object(PR_ATTACH_DATA_BIN, &object),
            ],
        ));
        let tnef = decode(&bytes).unwrap();
        assert_eq!(tnef.files.len(), 1);
        let file = &tnef.files[0];
        assert_eq!(file.name.as_deref(), Some("Inner subject.eml"));
        assert_eq!(file.mime_type, "message/rfc822");
        let parsed = crate::parse::PARSER.parse(&file.data).unwrap();
        assert_eq!(parsed.subject(), Some("Inner subject"));
        let from = parsed.from().unwrap().first().unwrap();
        assert_eq!(from.name(), Some("Eve"));
        assert_eq!(from.address(), Some("eve@example.com"));
        assert_eq!(
            parsed.date().map(|date| date.to_timestamp()),
            Some(1_764_547_200)
        );
        assert_eq!(
            parsed.body_text(0).as_deref().map(str::trim),
            Some("Inner body")
        );
        assert_eq!(parsed.attachments().len(), 1);
    }

    /// The attributes of an attachment that embeds the message `stream` holds.
    fn embedding(stream: &[u8]) -> Vec<Vec<u8>> {
        let mut object = vec![0_u8; OBJECT_PREFIX];
        object.extend_from_slice(stream);
        file_attributes(
            "FWD.MSG",
            b"",
            &[
                Prop::Long(PR_ATTACH_METHOD, ATTACH_EMBEDDED_MESSAGE),
                Prop::Object(PR_ATTACH_DATA_BIN, &object),
            ],
        )
    }

    #[test]
    fn messages_nested_too_deep_stay_containers_and_the_output_stays_small() {
        let mut bytes = stream(&file_attributes("deep.txt", b"deepest", &[]));
        for _ in 0..60 {
            bytes = stream(&embedding(&bytes));
        }
        let tnef = decode(&bytes).unwrap();
        assert_eq!(tnef.files.len(), 1);
        assert_eq!(tnef.files[0].mime_type, "message/rfc822");
        assert!(
            tnef.files[0].data.len() < bytes.len() * 8,
            "{} bytes from {}",
            tnef.files[0].data.len(),
            bytes.len()
        );

        // Each level that was unpacked holds the next; the last holds the
        // rest as the container it came in, which can be unpacked in turn.
        let mut message = tnef.files[0].data.to_vec();
        for _ in 1..MAX_EMBEDDED_DEPTH {
            message = crate::parse::part(&message, &fluxmail_proto::PartId("2".to_owned()))
                .expect("the next message");
        }
        let body = crate::parse::body(fluxmail_proto::MessageId::new(1), &message);
        assert_eq!(body.attachments[0].mime_type, "application/ms-tnef");
        assert_eq!(body.attachments[0].name.as_deref(), Some("winmail.dat"));
        assert_eq!(body.attachments[1].mime_type, "message/rfc822");
    }

    #[test]
    fn embedded_messages_share_one_byte_budget() {
        let inner = stream(&file_attributes("a.bin", &[7; 1000], &[]));
        let mut attributes = embedding(&inner);
        attributes.extend(embedding(&inner));
        let bytes = stream(&attributes);

        let mut budget = 2000;
        let tnef = decode_within(&bytes, MAX_EMBEDDED_DEPTH, &mut budget).unwrap();

        let types: Vec<&str> = tnef
            .files
            .iter()
            .map(|file| file.mime_type.as_str())
            .collect();
        assert_eq!(types, ["message/rfc822", "application/ms-tnef"]);
        assert_eq!(tnef.files[1].data, &inner[..]);
    }

    /// `attOemCodepage` for `page`.
    fn code_page(page: u32) -> Vec<u8> {
        let mut value = page.to_le_bytes().to_vec();
        value.extend_from_slice(&[0; 4]);
        attribute_bytes(LEVEL_MESSAGE, ATT_OEM_CODEPAGE, &value)
    }

    #[test]
    fn eight_bit_text_is_read_in_the_code_page_of_the_stream() {
        // "报告.docx" and "你好" in GBK.
        const TITLE: &[u8] = b"\xB1\xA8\xB8\xE6.docx\0";
        const HELLO: &[u8] = b"\xC4\xE3\xBA\xC3\0";
        let mut attributes = vec![attribute_bytes(LEVEL_MESSAGE, ATT_BODY, HELLO)];
        let mut file = file_attributes("", b"data", &[]);
        file[2] = attribute_bytes(LEVEL_ATTACHMENT, ATT_ATTACH_TITLE, TITLE);
        attributes.extend(file);
        // The code page counts for what stands before it too.
        attributes.push(code_page(936));
        let bytes = stream(&attributes);
        let tnef = decode(&bytes).unwrap();
        assert_eq!(tnef.text.as_deref(), Some("你好"));
        assert_eq!(tnef.files[0].name.as_deref(), Some("报告.docx"));
    }

    #[test]
    fn the_html_is_read_in_its_own_code_page() {
        // "日本" in Shift_JIS, in a stream whose other strings are in 1252.
        let bytes = stream(&[
            code_page(1252),
            attribute_bytes(
                LEVEL_MESSAGE,
                ATT_MAPI_PROPS,
                &mapi(&[
                    Prop::Binary(PR_HTML, b"<p>\x93\xFA\x96\x7B</p>"),
                    Prop::Long(PR_INTERNET_CPID, 932),
                ]),
            ),
        ]);
        assert_eq!(decode(&bytes).unwrap().html.as_deref(), Some("<p>日本</p>"));
    }

    #[test]
    fn a_stream_that_breaks_off_gives_what_came_before() {
        let mut attributes = file_attributes("a.txt", b"first", &[]);
        attributes.extend(file_attributes("b.txt", b"second", &[]));
        let whole = stream(&attributes);
        let cut = whole.len() - 37;
        let tnef = decode(&whole[..cut]).unwrap();
        assert_eq!(tnef.files.len(), 1);
        assert_eq!(tnef.files[0].data, &b"first"[..]);
    }

    #[test]
    fn files_past_the_limit_are_not_listed() {
        let one = file_attributes("a", b"x", &[]);
        let attributes: Vec<Vec<u8>> = std::iter::repeat_n(one, MAX_UNPACKED_FILES + 1)
            .flatten()
            .collect();
        let bytes = stream(&attributes);
        assert_eq!(decode(&bytes).unwrap().files.len(), MAX_UNPACKED_FILES);
    }

    #[test]
    fn what_is_no_tnef_is_refused() {
        assert_eq!(decode(b""), None);
        assert_eq!(decode(b"PK\x03\x04 not a tnef stream"), None);
        assert!(is_tnef_part("application/ms-tnef", None));
        assert!(is_tnef_part(
            "application/octet-stream",
            Some("WinMail.dat")
        ));
        assert!(!is_tnef_part("application/octet-stream", Some("data.bin")));
        assert!(!is_tnef_part("text/plain", Some("winmail.dat")));
    }
}
