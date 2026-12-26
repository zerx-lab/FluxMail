use std::fs::File;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use fluxmail_proto::{ATTACHMENT_CHUNK_BYTES, Bytes, Command, Query, Response, StagedProbe};
use sha2::{Digest, Sha256};

use super::{Engine, Leases};
use crate::Error;
use crate::testing::{Fixture, manual_sync};

#[test]
fn chunked_stage_is_private_until_sealed_and_cannot_be_rewritten() {
    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let mut bytes = b"start\0".to_vec();
    bytes.extend((0u8..=255).cycle().take(ATTACHMENT_CHUNK_BYTES));
    bytes.extend_from_slice(b"end");
    let size = u64::try_from(bytes.len()).unwrap();
    let Response::BeginAttachmentStage(token) =
        engine.query(Query::BeginAttachmentStage { size }).unwrap()
    else {
        panic!("not a stage token");
    };
    let read = || Query::StagedAttachment {
        token: token.clone(),
    };
    let probe = || Query::StagedAttachmentProbe {
        token: token.clone(),
    };
    let finish = || Query::FinishAttachmentStage {
        token: token.clone(),
    };
    let append = |offset, chunk: &[u8]| Query::AppendAttachmentStage {
        token: token.clone(),
        offset,
        bytes: Bytes(chunk.to_vec()),
    };
    let (start, rest) = bytes.split_at(6);
    let (full, end) = rest.split_at(ATTACHMENT_CHUNK_BYTES);
    let mut offset = 0;
    for chunk in [start, full, end] {
        assert_eq!(
            engine.query(append(offset, chunk)).unwrap(),
            Response::AppendAttachmentStage
        );
        offset += u64::try_from(chunk.len()).unwrap();
        assert!(engine.query(read()).is_err());
        assert!(engine.query(probe()).is_err());
    }

    let expected = StagedProbe {
        size,
        prefix: Bytes(bytes.split_at(512).0.to_vec()),
        sha256: format!("{:x}", Sha256::digest(&bytes)),
    };
    assert_eq!(
        engine.query(finish()).unwrap(),
        Response::FinishAttachmentStage(expected.clone())
    );
    assert!(engine.query(finish()).is_err());
    assert!(engine.query(append(size, b"!")).is_err());
    assert_eq!(
        engine.query(probe()).unwrap(),
        Response::StagedAttachmentProbe(Some(expected))
    );
    let expected = Response::StagedAttachment(Bytes(bytes));
    assert_eq!(engine.query(read()).unwrap(), expected);
    assert_eq!(engine.query(read()).unwrap(), expected);
    engine
        .execute(Command::ReleaseStagedAttachment {
            token: token.clone(),
        })
        .unwrap();
    assert!(engine.query(probe()).is_err());
    assert!(engine.query(read()).is_err());
}

#[test]
fn empty_and_short_files_have_exact_prefixes_and_lowercase_digests() {
    let leases = Leases::default();
    for (bytes, digest) in [
        (
            b"".as_slice(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc".as_slice(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
    ] {
        let size = u64::try_from(bytes.len()).unwrap();
        let token = leases.begin_stage(size).unwrap();
        if !bytes.is_empty() {
            leases.append_stage(&token, 0, bytes).unwrap();
        }
        let probe = leases.finish_stage(&token).unwrap();
        assert_eq!(probe.prefix.0, bytes);
        assert_eq!(probe.size, size);
        assert_eq!(probe.sha256, digest);
    }
}

#[test]
fn legacy_stage_is_already_sealed_but_has_no_probe() {
    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let bytes = Bytes(vec![7; ATTACHMENT_CHUNK_BYTES + 1]);
    let Response::StageAttachment(token) = engine
        .query(Query::StageAttachment {
            bytes: bytes.clone(),
        })
        .unwrap()
    else {
        panic!("not a stage token");
    };
    assert!(
        engine
            .attachments
            .append_stage(&token, 0, b"write")
            .is_err()
    );
    assert!(engine.attachments.finish_stage(&token).is_err());
    assert_eq!(
        engine
            .query(Query::StagedAttachmentProbe {
                token: token.clone(),
            })
            .unwrap(),
        Response::StagedAttachmentProbe(None)
    );
    assert_eq!(
        engine.query(Query::StagedAttachment { token }).unwrap(),
        Response::StagedAttachment(bytes)
    );
}

#[test]
fn invalid_chunks_and_early_finish_permanently_abort_the_upload() {
    let leases = Leases::default();
    let oversize = vec![0; ATTACHMENT_CHUNK_BYTES + 1];
    for (offset, bytes, size) in [
        (0, b"b".as_slice(), 2), // replay
        (2, b"b".as_slice(), 3), // gap
        (u64::MAX, b"b".as_slice(), u64::MAX),
        (1, b"".as_slice(), 2),
        (1, b"bc".as_slice(), 2),
        (1, oversize.as_slice(), u64::MAX),
    ] {
        let token = leases.begin_stage(size).unwrap();
        leases.append_stage(&token, 0, b"a").unwrap();
        assert!(matches!(
            leases.append_stage(&token, offset, bytes),
            Err(Error::InvalidTransfer(_))
        ));
        assert!(matches!(
            leases.append_stage(&token, 1, b"b"),
            Err(Error::File(_))
        ));
        assert!(leases.finish_stage(&token).is_err());
        leases.release(&token).unwrap();
    }
    let token = leases.begin_stage(2).unwrap();
    leases.append_stage(&token, 0, b"a").unwrap();
    assert!(leases.finish_stage(&token).is_err());
    assert!(leases.append_stage(&token, 1, b"b").is_err());
    assert!(leases.probe(&token).is_err());
}

#[test]
fn staged_files_lie_in_the_folder_the_host_names() {
    let folder = tempfile::tempdir().unwrap();
    let leases = Leases::new(Some(folder.path().to_owned()));
    let token = leases.stage(b"kept").unwrap();
    assert!(leases.probe(&token).is_ok());
    let gone = Leases::new(Some(folder.path().join("missing")));
    assert!(matches!(gone.stage(b"kept"), Err(Error::Storage(_))));
    assert!(matches!(gone.begin_stage(1), Err(Error::Storage(_))));
}

#[test]
fn failed_file_write_revokes_the_token() {
    let leases = Leases::default();
    let token = leases.begin_stage(1).unwrap();
    let read_only = tempfile::NamedTempFile::new().unwrap();
    leases.lookup(&token).unwrap().lock().unwrap().file = File::open(read_only.path()).unwrap();
    assert!(matches!(
        leases.append_stage(&token, 0, b"a"),
        Err(Error::Storage(_))
    ));
    assert!(matches!(leases.finish_stage(&token), Err(Error::File(_))));
}

#[test]
fn release_does_not_wait_for_a_busy_cursor_or_allow_republication() {
    let leases = Leases::default();
    let token = leases.begin_stage(1).unwrap();
    let stage = leases.lookup(&token).unwrap();
    let (done, released) = mpsc::channel();
    thread::scope(|scope| {
        let cursor = stage.lock().unwrap();
        scope.spawn(|| {
            leases.release(&token).unwrap();
            done.send(()).unwrap();
        });
        released.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(cursor);
        assert!(leases.probe(&token).is_err());
    });
    drop(stage);
    assert!(leases.append_stage(&token, 0, b"a").is_err());
    assert!(leases.finish_stage(&token).is_err());
    leases.release(&token).unwrap();
}
