//! Archives besides ZIP: compressed streams, 7z and RAR. Entries that need a
//! password are listed but never opened.

use std::{
    borrow::Cow,
    io::{Cursor, Read},
};

use super::{ArchiveEntry, decode_zip_name};
use crate::attachment_security::{MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRY_BYTES, is_traversal_path};

/// How much one preview unpacks on its way to an entry. The files before it
/// in a solid archive, or in a compressed TAR, have to be unpacked as well.
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
/// What a decoder may set aside for its dictionary, in KiB.
const DICTIONARY_KIB: u32 = 128 * 1024;

/// The compression of a single stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

/// What `bytes` unpack to, up to [`MAX_UNPACKED_BYTES`].
pub(super) fn unpack(bytes: &[u8], codec: Codec) -> Result<Box<dyn Read + '_>, String> {
    let limit = MAX_UNPACKED_BYTES;
    Ok(match codec {
        Codec::Gzip => Box::new(flate2::read::GzDecoder::new(bytes).take(limit)),
        Codec::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(bytes).take(limit)),
        Codec::Xz => {
            Box::new(lzma_rust2::XzReader::new_mem_limit(bytes, true, DICTIONARY_KIB).take(limit))
        }
        Codec::Zstd => Box::new(
            ruzstd::decoding::StreamingDecoder::new_with_max_window_size(
                bytes,
                u64::from(DICTIONARY_KIB) * 1024,
            )
            .map_err(|error| error.to_string())?
            .take(limit),
        ),
    })
}

/// The entries of an archive, and whether some are left out.
pub(super) type Listing = (Vec<ArchiveEntry>, bool);

fn seven_zip(
    bytes: &[u8],
) -> Result<sevenz_rust2::ArchiveReader<Cursor<&[u8]>>, sevenz_rust2::Error> {
    let mut reader = sevenz_rust2::ArchiveReader::new_with_memory_limit(
        Cursor::new(bytes),
        sevenz_rust2::Password::empty(),
        usize::try_from(DICTIONARY_KIB).unwrap_or(usize::MAX),
    )?;
    // Each thread would hold a dictionary of its own.
    reader.set_thread_count(1);
    Ok(reader)
}

pub(super) fn list_seven_zip(bytes: &[u8]) -> Result<Listing, String> {
    let reader = seven_zip(bytes).map_err(|error| error.to_string())?;
    let archive = reader.archive();
    let entries = archive
        .files
        .iter()
        .enumerate()
        .filter(|(_, file)| !file.is_anti_item && !is_traversal_path(&file.name))
        .take(MAX_ARCHIVE_ENTRIES)
        .map(|(index, file)| ArchiveEntry {
            path: file.name.clone(),
            size: file.size,
            compressed_size: file.compressed_size,
            is_dir: file.is_directory,
            encrypted: archive.is_file_encrypted(index),
        })
        .collect();
    Ok((entries, archive.files.len() > MAX_ARCHIVE_ENTRIES))
}

pub(super) fn extract_seven_zip(bytes: &[u8], path: &str) -> Result<Vec<u8>, String> {
    let mut reader = seven_zip(bytes).map_err(|error| error.to_string())?;
    let files = &reader.archive().files;
    let at = files
        .iter()
        .position(|file| file.name == path && !file.is_directory)
        .ok_or_else(|| "Archive entry not found.".to_owned())?;
    check_sizes(files.iter().take(at + 1).map(|file| file.size))?;
    reader.read_file(path).map_err(|error| error.to_string())
}

fn rar(bytes: &[u8]) -> Result<rars::Archive, String> {
    rars::ArchiveReader::read_with_options(bytes, rar_options()).map_err(|error| error.to_string())
}

fn rar_options() -> rars::ArchiveReadOptions<'static> {
    let mut options = rars::ArchiveReadOptions::default();
    options.max_header_count = Some(200_000);
    options.max_header_bytes = Some(64 * 1024 * 1024);
    options.rar50_dictionary_size_limit = Some(u64::from(DICTIONARY_KIB) * 1024);
    options.max_total_output_bytes = Some(MAX_UNPACKED_BYTES);
    options
}

/// The name of a RAR member with `/` between its folders, whichever way its
/// version of the format writes them.
fn rar_path(member: &rars::ArchiveMember) -> String {
    let name = member
        .decoded_name(None)
        .unwrap_or(Cow::Borrowed(&member.meta.name));
    decode_zip_name(&name).replace('\\', "/")
}

pub(super) fn list_rar(bytes: &[u8]) -> Result<Listing, String> {
    let archive = rar(bytes)?;
    let mut entries = Vec::new();
    for member in archive.members() {
        if entries.len() >= MAX_ARCHIVE_ENTRIES {
            return Ok((entries, true));
        }
        let path = rar_path(&member);
        if path.is_empty() || is_traversal_path(&path) {
            continue;
        }
        entries.push(ArchiveEntry {
            path,
            size: member.meta.unpacked_size,
            compressed_size: member.meta.packed_size,
            is_dir: member.meta.is_directory,
            encrypted: member.meta.is_encrypted,
        });
    }
    Ok((entries, false))
}

pub(super) fn extract_rar(bytes: &[u8], path: &str) -> Result<Vec<u8>, String> {
    let archive = rar(bytes)?;
    let (index, member) = archive
        .members()
        .enumerate()
        .find(|(_, member)| member.meta.has_payload() && rar_path(member) == path)
        .ok_or_else(|| "Archive entry not found.".to_owned())?;
    check_sizes([member.meta.unpacked_size])?;
    archive
        .read_member_at_with_options(index, rar_options())
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Archive entry not found.".to_owned())
}

/// Refuses an entry too large to preview, the last of `sizes`, and one behind
/// too much else.
fn check_sizes(sizes: impl IntoIterator<Item = u64>) -> Result<(), String> {
    let (mut total, mut last) = (0_u64, 0);
    for size in sizes {
        total = total.saturating_add(size);
        last = size;
    }
    if last > MAX_ARCHIVE_ENTRY_BYTES || total > MAX_UNPACKED_BYTES {
        return Err("Archive entry exceeds safe preview size limit.".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    use super::*;

    fn files((entries, truncated): Listing) -> Vec<(String, u64, bool)> {
        assert!(!truncated);
        entries
            .into_iter()
            .filter(|entry| !entry.is_dir)
            .map(|entry| (entry.path, entry.size, entry.encrypted))
            .collect()
    }

    #[test]
    fn a_seven_zip_lists_and_opens_its_files_but_not_locked_ones() {
        // Both made by 7-Zip.
        let open = STANDARD
            .decode(
                "N3q8ryccAAQeAZpOjAAAAAAAAAAhAAAAAAAAAI1I5DQBABN4RG9tZSBvcGVucyBhdCBkdXNrCgAAAIEz\
                 B64Pz4CuDA/r6py/Nj3+cG8h8gG1zs7VviphgEMhdPKlmzD7NBI+HJ6sQgORCB8RM+yFX9kDS4mmW6mR\
                 WqVLcPXDZpe+hpqy1trtzcplwVdZvkDlU3ouZqnw/XFhu2Fct4+A+7zesDTDT00IygAAABcGGAEJdAAH\
                 CwEAASMDAQEFXQAQAAAMgJIKAW/03vQAAA==",
            )
            .unwrap();
        let mut listed = files(list_seven_zip(&open).unwrap());
        listed.sort();
        assert_eq!(
            listed,
            [
                ("a.txt".to_owned(), 1, false),
                ("docs/notes.txt".to_owned(), 19, false)
            ]
        );
        assert_eq!(
            extract_seven_zip(&open, "docs/notes.txt").unwrap(),
            b"Dome opens at dusk\n"
        );
        assert!(extract_seven_zip(&open, "docs").is_err());

        let locked = STANDARD
            .decode(
                "N3q8ryccAAR1b6i3IAAAAAAAAAB6AAAAAAAAAO2xpTmkl1qhxXS06EAL2WUQ7MB35Wd//CjmwOJYI8hQ\
                 in92LwEEBgABCSAABwsBAAIkBvEHARJTD96KO0nq7/c8kjreNT4YEnAhIQEAAQAMFxMACAoBuN7JiwAA\
                 BQEZAQARHwBkAG8AYwBzAC8AbgBvAHQAZQBzAC4AdAB4AHQAAAAZBAAAAAAUCgEAFQoCM62V3QEVBgEA\
                 IICkgQAA",
            )
            .unwrap();
        assert_eq!(
            files(list_seven_zip(&locked).unwrap()),
            [("docs/notes.txt".to_owned(), 19, true)]
        );
        assert!(extract_seven_zip(&locked, "docs/notes.txt").is_err());
        assert!(list_seven_zip(&open[..60]).is_err());
    }

    #[test]
    fn a_rar_lists_and_opens_its_files_but_not_locked_ones() {
        // From the tests of the `rars` crate: RAR 5, solid, and RAR 4 with
        // every other file locked.
        let solid = STANDARD
            .decode(
                "UmFyIRoHAQAgtvoRCgEFBgQFAQGAgABb8tlDRAIDLq8AAJ4AIIAbAAloZWxsby50eHQiAgAsiXq1gW1d\
                 EzRZWEDWzlcpB2wL4keyIC26sbiVe5GcUgoDAjSo4esF1twBxrAsJAQy+jO+YV+AJBpcAlbdMGYghAgQ\
                 UXf7XG+7b7s7xQKiix1Gde3yWHYl8GRGG0lxQwIDLoUAAIkAIMAbAAh0aW55LnR4dCICAJIMFITCGXwf\
                 6FSa70KJuZPIj10BM70g1NZZXe8m0zi2CgMC0LHh6wXW3AFFHQJPiB13VlEDBQQA",
            )
            .unwrap();
        assert_eq!(
            files(list_rar(&solid).unwrap()),
            [
                ("hello.txt".to_owned(), 30, false),
                ("tiny.txt".to_owned(), 9, false)
            ]
        );
        assert_eq!(extract_rar(&solid, "tiny.txt").unwrap().len(), 9);
        assert_eq!(extract_rar(&solid, "hello.txt").unwrap().len(), 30);

        let mixed = STANDARD
            .decode(
                "UmFyIRoHAM+QcwAADQAAAAAAAAAqY3QgkCoAEgAAABIAAAACVW5a7mRXdlgdMAUAIAAAAGEudHh0APD8\
                 TBtUaGlzIGlzIGZyb20gYS50eHRfjnQklDIAIAAAABIAAAAChRT6qWdXdlgdMwUAIAAAAGIudHh0vgIb\
                 mnkqilUAsHKgNMn59g0Qf6jR1nzr1KS2yNRrgooen66wDfjatsdECurku8d0IJAqABIAAAASAAAAAjU9\
                 mpRuV3ZYHTAFACAAAABjLnR4dACwPkgtVGhpcyBpcyBmcm9tIGMudHh07cp0JJQyACAAAAASAAAAAiXh\
                 uiZNZHZYHTMFACAAAABkLnR4dK/ifRPzpVNSAPD7YY92+D/JR2gbUC02jMB4ydOpRar2iQPcvhjgjGZX\
                 2wT16cQ9ewBABwA=",
            )
            .unwrap();
        let locked: Vec<bool> = files(list_rar(&mixed).unwrap())
            .into_iter()
            .map(|(_, _, locked)| locked)
            .collect();
        assert_eq!(locked, [false, true, false, true]);
        assert_eq!(extract_rar(&mixed, "c.txt").unwrap(), b"This is from c.txt");
        assert!(extract_rar(&mixed, "b.txt").is_err());
        assert!(list_rar(b"Rar!\x1a\x07\x01\x00broken").is_err());
    }
}
