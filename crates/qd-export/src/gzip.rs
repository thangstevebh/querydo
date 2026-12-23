use std::io::{self, Write};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread;

use flate2::{Compress, Compression, Crc, FlushCompress};

/// Close to level 6 in size for half its time.
const LEVEL: u32 = 3;

/// Deflated on its own: the size of the file is the same as without the cuts.
const BLOCK: usize = 1 << 20;

/// One thread takes as long as the fastest server sends 10 million rows of values that do not
/// repeat; two leave it time.
const THREADS: usize = 2;

/// No name, no time, no system: the file is the same whenever it is written.
const HEADER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];

/// An empty last block, after blocks that each end on a whole byte.
const END: [u8; 2] = [3, 0];

/// One gzip stream, whose blocks are compressed next to the thread that writes the rows as text.
/// Dropped without [`finish`](Self::finish), it leaves `inner` cut short.
pub struct Gzip<W> {
    inner: W,
    block: Vec<u8>,
    crc: Crc,
    /// None before the first whole block: a small file needs no threads.
    threads: Vec<Deflater>,
    /// Blocks given to the threads in turn, and those of them already written.
    given: usize,
    written: usize,
}

struct Deflater {
    blocks: SyncSender<Vec<u8>>,
    deflated: Receiver<io::Result<Vec<u8>>>,
}

impl<W: Write> Gzip<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            block: Vec::new(),
            crc: Crc::new(),
            threads: Vec::new(),
            given: 0,
            written: 0,
        }
    }

    pub fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let taken = buf.len().min(BLOCK - self.block.len());
        self.block.extend_from_slice(&buf[..taken]);
        self.crc.update(&buf[..taken]);
        if self.block.len() == BLOCK {
            let block = std::mem::replace(&mut self.block, Vec::with_capacity(BLOCK));
            self.give(block)?;
        }
        Ok(taken)
    }

    /// Writes what is left, and says what the disk answers to that.
    pub fn finish(mut self) -> io::Result<W> {
        while self.written < self.given {
            self.write_next()?;
        }
        self.start()?;
        let block = std::mem::take(&mut self.block);
        if !block.is_empty() {
            self.inner.write_all(&deflate(&mut deflater(), &block)?)?;
        }
        self.inner.write_all(&END)?;
        self.inner.write_all(&self.crc.sum().to_le_bytes())?;
        // Modulo 2^32, as gzip has it.
        self.inner.write_all(&self.crc.amount().to_le_bytes())?;
        self.inner.flush()?;
        Ok(self.inner)
    }

    fn start(&mut self) -> io::Result<()> {
        if self.given == 0 {
            self.inner.write_all(&HEADER)?;
        }
        Ok(())
    }

    fn give(&mut self, block: Vec<u8>) -> io::Result<()> {
        if self.threads.is_empty() {
            self.start()?;
            for _ in 0..THREADS {
                self.threads.push(Deflater::start()?);
            }
        }
        // One block at work and one that waits for each thread, so memory stays the same.
        if self.given - self.written == THREADS * 2 {
            self.write_next()?;
        }
        let thread = &self.threads[self.given % THREADS];
        self.given += 1;
        thread.blocks.send(block).map_err(|_| stopped())
    }

    fn write_next(&mut self) -> io::Result<()> {
        let thread = &self.threads[self.written % THREADS];
        self.written += 1;
        let deflated = thread.deflated.recv().map_err(|_| stopped())??;
        self.inner.write_all(&deflated)
    }
}

impl Deflater {
    fn start() -> io::Result<Self> {
        let (blocks, waiting) = sync_channel::<Vec<u8>>(2);
        let (done, deflated) = sync_channel(2);
        // It ends by itself once the stream drops its ends of the channels; it never touches the
        // file.
        thread::Builder::new()
            .name("qd-gzip".to_owned())
            .spawn(move || {
                let mut deflater = deflater();
                for block in waiting {
                    if done.send(deflate(&mut deflater, &block)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { blocks, deflated })
    }
}

fn deflater() -> Compress {
    Compress::new(Compression::new(LEVEL), false)
}

/// `block` alone, up to a whole byte.
fn deflate(deflater: &mut Compress, block: &[u8]) -> io::Result<Vec<u8>> {
    deflater.reset();
    let mut out = Vec::with_capacity(block.len() / 2 + 64);
    loop {
        let read = deflater.total_in() as usize;
        deflater.compress_vec(&block[read..], &mut out, FlushCompress::Sync)?;
        if deflater.total_in() as usize == block.len() && out.len() < out.capacity() {
            return Ok(out);
        }
        out.reserve(block.len() / 4 + 64);
    }
}

fn stopped() -> io::Error {
    io::Error::other("the compression stopped")
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::GzDecoder;

    use super::*;

    /// Bytes that do not compress.
    fn noise(len: usize) -> Vec<u8> {
        let mut seed = 1u64;
        let bytes = std::iter::repeat_with(|| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 56) as u8
        });
        bytes.take(len).collect()
    }

    fn write_all<W: Write>(gzip: &mut Gzip<W>, mut buf: &[u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let taken = gzip.write(buf)?;
            buf = &buf[taken..];
        }
        Ok(())
    }

    fn gzip(data: &[u8], chunk: usize) -> Vec<u8> {
        let mut gzip = Gzip::new(Vec::new());
        for chunk in data.chunks(chunk) {
            write_all(&mut gzip, chunk).unwrap();
        }
        gzip.finish().unwrap()
    }

    /// One member, which the simplest reader takes whole.
    fn gunzip(bytes: &[u8]) -> Vec<u8> {
        let mut reader = GzDecoder::new(bytes);
        let mut data = Vec::new();
        reader.read_to_end(&mut data).unwrap();
        assert!(reader.into_inner().is_empty(), "bytes after the end");
        data
    }

    #[test]
    fn every_size_comes_back() {
        let text: Vec<u8> = (0..1_200_000)
            .flat_map(|n: u32| format!("{n},").into_bytes())
            .collect();
        let noise = noise(BLOCK * 7 + 3);
        for data in [&text, &noise] {
            for len in [
                0,
                1,
                BLOCK - 1,
                BLOCK,
                BLOCK + 1,
                BLOCK * 2,
                BLOCK * 4,
                BLOCK * 5,
                data.len(),
            ] {
                for chunk in [4_093, 64 << 10, BLOCK * 3] {
                    let bytes = gzip(&data[..len], chunk);
                    assert!(gunzip(&bytes) == data[..len], "{len} bytes by {chunk}");
                }
            }
        }
    }

    #[test]
    fn the_system_reads_it() {
        let data = noise(BLOCK * 3 + 17);
        let path = std::env::temp_dir().join(format!("qd-gzip-{}.gz", std::process::id()));
        std::fs::write(&path, gzip(&data, 64 << 10)).unwrap();
        let output = std::process::Command::new("gzip")
            .args(["-d", "-c"])
            .arg(&path)
            .output()
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(output.status.success());
        assert!(output.stdout == data);
    }

    #[test]
    fn a_small_stream_starts_no_thread() {
        let mut small = Gzip::new(Vec::new());
        write_all(&mut small, &noise(BLOCK - 1)).unwrap();
        assert!(small.threads.is_empty());
        write_all(&mut small, b"1").unwrap();
        assert_eq!(small.threads.len(), THREADS);
    }

    /// Takes so many bytes, then is full.
    struct Disk(usize);

    impl Write for Disk {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.0 == 0 {
                return Err(io::ErrorKind::StorageFull.into());
            }
            let taken = buf.len().min(self.0);
            self.0 -= taken;
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_disk_full_for_the_end_is_an_error() {
        let whole = gzip(b"a few rows", 64).len();
        for room in 0..=whole {
            let mut gzip = Gzip::new(Disk(room));
            write_all(&mut gzip, b"a few rows").unwrap();
            assert_eq!(gzip.finish().is_ok(), room == whole, "{room} of {whole}");
        }
    }

    #[test]
    fn a_disk_full_midway_is_an_error_before_the_end() {
        let data = noise(BLOCK * 12);
        let mut gzip = Gzip::new(Disk(BLOCK));
        let error = write_all(&mut gzip, &data).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    }
}
