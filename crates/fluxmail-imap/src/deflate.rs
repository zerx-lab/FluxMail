//! COMPRESS=DEFLATE (RFC 4978): raw deflate in both directions, with a
//! sync flush at the end of every write batch so the peer can read what it
//! was sent without waiting for more.

use std::io::{self, Read, Write};

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

/// How much compressed data is read from the connection at once, and the
/// space reserved for compressor output.
const CHUNK: usize = 16 * 1024;

/// Compressed output held back before it is written out without a flush,
/// so a large literal does not pile up in memory.
const PENDING_LIMIT: usize = 64 * 1024;

/// The two halves of a compressed connection. It holds no stream: each call
/// is handed the one underneath, so the layer sits on a TLS stream, a plain
/// socket or another layer alike.
pub(crate) struct Deflate {
    inflate: Decompress,
    deflate: Compress,
    /// Compressed bytes read from the connection and not yet inflated:
    /// `raw[from..]`.
    raw: Vec<u8>,
    from: usize,
    out: Vec<u8>,
    /// Whether the last read filled its buffer: the decompressor may still
    /// hold output it had no room for, though all input is used.
    backlog: bool,
}

impl Deflate {
    /// Starts compression. `received` holds bytes that arrived on the
    /// connection after the command that asked for compression was
    /// answered: they are already compressed.
    pub(crate) fn new(received: &[u8]) -> Self {
        Self {
            inflate: Decompress::new(false),
            deflate: Compress::new(Compression::default(), false),
            raw: received.to_vec(),
            from: 0,
            out: Vec::new(),
            backlog: false,
        }
    }

    /// Reads decompressed bytes into `buf`; `Ok(0)` at the end of the
    /// connection.
    pub(crate) fn read(&mut self, inner: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let pending = self.raw.get(self.from..).unwrap_or_default();
            if !pending.is_empty() || self.backlog {
                let in_before = self.inflate.total_in();
                let out_before = self.inflate.total_out();
                let status = self
                    .inflate
                    .decompress(pending, buf, FlushDecompress::None)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                let used = delta(self.inflate.total_in(), in_before)?;
                let produced = delta(self.inflate.total_out(), out_before)?;
                self.from += used;
                if self.from >= self.raw.len() {
                    self.raw.clear();
                    self.from = 0;
                }
                self.backlog = produced == buf.len();
                if produced > 0 {
                    return Ok(produced);
                }
                if status == Status::StreamEnd {
                    return Ok(0);
                }
                if used > 0 {
                    // Header or block framing only: more input may be
                    // buffered, else read some.
                    continue;
                }
            }
            let mut chunk = [0u8; CHUNK];
            let read = inner.read(&mut chunk)?;
            let Some(received) = chunk.get(..read).filter(|received| !received.is_empty()) else {
                return Ok(0);
            };
            if self.from >= self.raw.len() {
                self.raw.clear();
                self.from = 0;
            }
            self.raw.extend_from_slice(received);
        }
    }

    /// Compresses `buf`; nothing reaches the connection before
    /// [`flush`](Self::flush) unless a lot is pending.
    pub(crate) fn write(&mut self, inner: &mut impl Write, buf: &[u8]) -> io::Result<usize> {
        self.compress(buf, FlushCompress::None)?;
        if self.out.len() >= PENDING_LIMIT {
            self.drain(inner)?;
        }
        Ok(buf.len())
    }

    /// Ends the current batch with a sync flush and writes it out.
    pub(crate) fn flush(&mut self, inner: &mut impl Write) -> io::Result<()> {
        self.compress(&[], FlushCompress::Sync)?;
        self.drain(inner)?;
        inner.flush()
    }

    fn compress(&mut self, mut input: &[u8], flush: FlushCompress) -> io::Result<()> {
        loop {
            self.out.reserve(CHUNK);
            let space = self.out.capacity() - self.out.len();
            let in_before = self.deflate.total_in();
            let out_before = self.out.len();
            self.deflate
                .compress_vec(input, &mut self.out, flush)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            let used = delta(self.deflate.total_in(), in_before)?;
            input = input.get(used..).unwrap_or_default();
            // Output that left space unused means the compressor has
            // nothing more to say about this input.
            if input.is_empty() && self.out.len() - out_before < space {
                return Ok(());
            }
        }
    }

    fn drain(&mut self, inner: &mut impl Write) -> io::Result<()> {
        inner.write_all(&self.out)?;
        self.out.clear();
        Ok(())
    }
}

fn delta(after: u64, before: u64) -> io::Result<usize> {
    usize::try_from(after.saturating_sub(before))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "compressed block too large"))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn what_one_side_writes_the_other_reads() {
        let mut sender = Deflate::new(&[]);
        let mut wire = Vec::new();
        let message = b"A1 SELECT \"INBOX\"\r\n".repeat(500);
        sender.write(&mut wire, &message).unwrap();
        sender.flush(&mut wire).unwrap();
        assert!(wire.len() < message.len() / 4);

        // The first bytes may arrive with the answer that started
        // compression: they are handed over as `received`.
        let (early, late) = wire.split_at(5);
        let mut receiver = Deflate::new(early);
        let mut inner = Cursor::new(late.to_vec());
        let mut plain = Vec::new();
        let mut buf = [0u8; 100];
        loop {
            let read = receiver.read(&mut inner, &mut buf).unwrap();
            if read == 0 {
                break;
            }
            plain.extend_from_slice(buf.get(..read).unwrap());
        }
        assert_eq!(plain, message);
    }

    #[test]
    fn each_flush_is_readable_on_its_own() {
        let mut sender = Deflate::new(&[]);
        let mut wire = Vec::new();
        sender.write(&mut wire, b"first\r\n").unwrap();
        sender.flush(&mut wire).unwrap();

        let mut receiver = Deflate::new(&[]);
        let mut inner = Cursor::new(wire);
        let mut buf = [0u8; 64];
        let read = receiver.read(&mut inner, &mut buf).unwrap();
        assert_eq!(buf.get(..read).unwrap(), b"first\r\n");
    }

    #[test]
    fn garbage_is_an_error_not_a_hang() {
        let mut receiver = Deflate::new(&[0xff, 0xff, 0xff, 0xff]);
        let mut inner = Cursor::new(Vec::new());
        let mut buf = [0u8; 16];
        let error = receiver.read(&mut inner, &mut buf).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
