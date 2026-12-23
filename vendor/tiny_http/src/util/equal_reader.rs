use std::io::{self, Read};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

// More than Wovi's 20 MiB attachment limit. Never wait for an arbitrarily large
// rejected body, or allocate memory proportional to an untrusted Content-Length.
const MAX_DISCARD_BYTES: usize = 24 * 1024 * 1024;
const DISCARD_BUFFER_BYTES: usize = 16 * 1024;

/// Reads exactly one body. Bounded cleanup preserves keep-alive only when all
/// remaining bytes are consumed; otherwise the connection must not be reused.
pub struct EqualReader<R: Read> {
    reader: R,
    size: usize,
    max_discard: usize,
    closed: Arc<AtomicBool>,
}

impl<R: Read> EqualReader<R> {
    pub fn new(reader: R, size: usize, closed: Arc<AtomicBool>) -> Self {
        Self::with_limit(reader, size, closed, MAX_DISCARD_BYTES)
    }

    pub fn with_limit(reader: R, size: usize, closed: Arc<AtomicBool>, max_discard: usize) -> Self {
        Self {
            max_discard,
            reader,
            size,
            closed,
        }
    }
}

impl<R: Read> Read for EqualReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.size == 0 || buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(self.size);
        match self.reader.read(&mut buf[..len]) {
            Ok(len) => {
                self.size -= len;
                Ok(len)
            }
            err => err,
        }
    }
}

impl<R: Read> Drop for EqualReader<R> {
    fn drop(&mut self) {
        if self.size <= self.max_discard {
            let mut buf = [0; DISCARD_BUFFER_BYTES];
            while self.size > 0 {
                match self.read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => (),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        if self.size != 0 {
            self.closed.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::EqualReader;
    use std::io::Read;

    #[test]
    fn test_limit() {
        use std::io::Cursor;

        let mut org_reader = Cursor::new("hello world".to_string().into_bytes());

        {
            let mut equal_reader = EqualReader::new(org_reader.by_ref(), 5, Default::default());

            let mut string = String::new();
            equal_reader.read_to_string(&mut string).unwrap();
            assert_eq!(string, "hello");
        }

        let mut string = String::new();
        org_reader.read_to_string(&mut string).unwrap();
        assert_eq!(string, " world");
    }

    #[test]
    fn test_not_enough() {
        use std::io::Cursor;

        let mut org_reader = Cursor::new("hello world".to_string().into_bytes());

        {
            let mut equal_reader = EqualReader::new(org_reader.by_ref(), 5, Default::default());

            let mut vec = [0];
            equal_reader.read_exact(&mut vec).unwrap();
            assert_eq!(vec[0], b'h');
        }

        let mut string = String::new();
        org_reader.read_to_string(&mut string).unwrap();
        assert_eq!(string, " world");
    }

    #[test]
    fn cleanup_is_bounded_and_incomplete_bodies_retire_the_connection() {
        use std::io::{self, Cursor};
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        struct Measured {
            left: usize,
            largest_read: usize,
            read: usize,
        }
        impl Read for Measured {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.largest_read = self.largest_read.max(buf.len());
                let n = self.left.min(buf.len());
                self.left -= n;
                self.read += n;
                Ok(n)
            }
        }
        let closed = Arc::new(AtomicBool::new(false));
        let mut source = Measured {
            left: 65537,
            largest_read: 0,
            read: 0,
        };
        drop(EqualReader::new(&mut source, 65537, closed.clone()));
        assert_eq!(source.read, 65537);
        assert!(source.largest_read <= super::DISCARD_BUFFER_BYTES);
        assert!(!closed.load(Ordering::Acquire));
        drop(EqualReader::new(
            &mut source,
            super::MAX_DISCARD_BYTES + 1,
            closed.clone(),
        ));
        assert_eq!(source.read, 65537, "oversized cleanup must not read at all");
        assert!(closed.load(Ordering::Acquire));
        closed.store(false, Ordering::Release);
        drop(EqualReader::new(Cursor::new(b"short"), 100, closed.clone()));
        assert!(
            closed.load(Ordering::Acquire),
            "truncated bodies cannot preserve keep-alive"
        );
    }
}
