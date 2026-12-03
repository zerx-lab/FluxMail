//! Microsoft TNEF (`application/ms-tnef`, usually named `winmail.dat`): the
//! container Outlook and Exchange wrap the files of a message in when they
//! send it as Rich Text.
//!
//! The decoder reads what a client shows: the files, with their names, types
//! and content ids, and a plain-text or HTML body when the container carries
//! one. It reads the stream the way MS-OXTNEF describes it: attributes at
//! message level and per attachment, and the MAPI properties some of them
//! hold. Rich Text bodies (compressed RTF) and embedded messages and OLE
//! objects are left alone: the container itself stays an attachment, so
//! nothing is lost.

use mail_parser::Charset;

use crate::compose::mime_type_for;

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

// MAPI property types (low half of a property tag).
const PT_STRING8: u32 = 0x001E;
const PT_UNICODE: u32 = 0x001F;
const PT_BINARY: u32 = 0x0102;
const PT_OBJECT: u32 = 0x000D;
const PT_LONG: u32 = 0x0003;
const MULTI_VALUED: u32 = 0x1000;

// MAPI property ids.
const PR_BODY: u32 = 0x1000;
const PR_HTML: u32 = 0x1013;
const PR_DISPLAY_NAME: u32 = 0x3001;
const PR_ATTACH_DATA_BIN: u32 = 0x3701;
const PR_ATTACH_FILENAME: u32 = 0x3704;
const PR_ATTACH_METHOD: u32 = 0x3705;
const PR_ATTACH_LONG_FILENAME: u32 = 0x3707;
const PR_ATTACH_MIME_TAG: u32 = 0x370E;
const PR_ATTACH_CONTENT_ID: u32 = 0x3712;

/// `PR_ATTACH_METHOD` of a file stored in the message.
const ATTACH_BY_VALUE: u32 = 1;
/// The kind of an attachment's rendering data that stands for an OLE object.
const RENDERING_OLE: u16 = 2;

/// What a TNEF stream holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Tnef<'a> {
    /// The plain-text body.
    pub text: Option<String>,
    /// The HTML body.
    pub html: Option<String>,
    /// The files, in the order the stream lists them.
    pub files: Vec<TnefFile<'a>>,
}

/// A file of a TNEF stream.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TnefFile<'a> {
    pub name: Option<String>,
    /// `type/subtype`, lowercase.
    pub mime_type: String,
    /// The content id, without angle brackets.
    pub content_id: Option<String>,
    pub data: &'a [u8],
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
    let mut reader = Reader { data, at: 0 };
    if reader.u32()? != SIGNATURE {
        return None;
    }
    reader.u16()?; // The key that ties attachments to the message.
    let mut tnef = Tnef::default();
    let mut pending: Option<Pending<'_>> = None;
    while let Some((level, id, value)) = attribute(&mut reader) {
        match (level, id) {
            (LEVEL_MESSAGE, ATT_BODY) => {
                if tnef.text.is_none() {
                    tnef.text = non_empty(eight_bit(value));
                }
            }
            (LEVEL_MESSAGE, ATT_MAPI_PROPS) => {
                properties(value, |id, kind, bytes| match id {
                    PR_BODY if tnef.text.is_none() => tnef.text = non_empty(string(kind, bytes)),
                    PR_HTML if tnef.html.is_none() => tnef.html = non_empty(string(kind, bytes)),
                    _ => {}
                });
            }
            (LEVEL_ATTACHMENT, ATT_ATTACH_RENDDATA) => {
                finish(pending.take(), &mut tnef.files);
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
                    file.title = non_empty(eight_bit(value));
                }
            }
            (LEVEL_ATTACHMENT, ATT_MAPI_PROPS | ATT_ATTACHMENT) => {
                if let Some(file) = &mut pending {
                    properties(value, |id, kind, bytes| file.property(id, kind, bytes));
                }
            }
            _ => {}
        }
    }
    finish(pending, &mut tnef.files);
    Some(tnef)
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
    ole: bool,
}

impl<'a> Pending<'a> {
    fn property(&mut self, id: u32, kind: u32, bytes: &'a [u8]) {
        match id {
            PR_ATTACH_LONG_FILENAME => self.long_name = non_empty(string(kind, bytes)),
            PR_ATTACH_FILENAME => self.short_name = non_empty(string(kind, bytes)),
            PR_DISPLAY_NAME => self.display_name = non_empty(string(kind, bytes)),
            PR_ATTACH_MIME_TAG => self.mime_type = non_empty(string(kind, bytes)),
            PR_ATTACH_CONTENT_ID => self.content_id = non_empty(string(kind, bytes)),
            PR_ATTACH_METHOD if kind == PT_LONG => {
                self.method = bytes
                    .get(..4)
                    .and_then(|number| number.try_into().ok())
                    .map(u32::from_le_bytes);
            }
            PR_ATTACH_DATA_BIN if kind == PT_BINARY && self.data.is_none() => {
                self.data = Some(bytes);
            }
            _ => {}
        }
    }
}

/// Adds the file `pending` describes to `files`: a file stored in the message,
/// not an embedded message or an OLE object.
fn finish<'a>(pending: Option<Pending<'a>>, files: &mut Vec<TnefFile<'a>>) {
    let Some(pending) = pending else {
        return;
    };
    if pending.ole
        || pending
            .method
            .is_some_and(|method| method != ATTACH_BY_VALUE)
    {
        return;
    }
    let Some(data) = pending.data else {
        return;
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
    .find(|name| !name.is_empty());
    let declared = pending
        .mime_type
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

/// The text of a string property of type `kind`.
fn string(kind: u32, bytes: &[u8]) -> String {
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
        PT_STRING8 | PT_BINARY => eight_bit(bytes),
        _ => String::new(),
    }
}

/// Text in an 8-bit code page: UTF-8 when it is valid UTF-8, else Windows-1252,
/// the code page of nearly all senders. The terminating NULs are removed.
fn eight_bit(bytes: &[u8]) -> String {
    let bytes = bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(&[][..], |last| bytes.get(..=last).unwrap_or_default());
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => Charset::from_label(b"windows-1252").map_or_else(
            || String::from_utf8_lossy(bytes).into_owned(),
            |charset| charset.decode(bytes).into_owned(),
        ),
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
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
    }

    /// A MAPI property block: counted properties, each a tag and its value.
    pub(crate) enum Prop<'a> {
        Unicode(u32, &'a str),
        Text(u32, &'a str),
        Long(u32, u32),
        Binary(u32, &'a [u8]),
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
                    data: &pdf,
                },
                TnefFile {
                    name: Some("logo.png".to_owned()),
                    mime_type: "image/png".to_owned(),
                    content_id: Some("logo@example.com".to_owned()),
                    data: &png,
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
        assert_eq!(tnef.files[0].data, b"inside");
        assert_eq!(tnef.files[0].name.as_deref(), Some("notes.txt"));
    }

    #[test]
    fn a_stream_that_breaks_off_gives_what_came_before() {
        let mut attributes = file_attributes("a.txt", b"first", &[]);
        attributes.extend(file_attributes("b.txt", b"second", &[]));
        let whole = stream(&attributes);
        let cut = whole.len() - 37;
        let tnef = decode(&whole[..cut]).unwrap();
        assert_eq!(tnef.files.len(), 1);
        assert_eq!(tnef.files[0].data, b"first");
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
