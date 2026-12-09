//! Size-bounded JSON exports returned by commands.

use std::io::{self, Write};

pub(crate) const MAX_EXPORT_BYTES: usize = 10 * 1024 * 1024;

pub(crate) fn serialize_export<T: serde::Serialize>(
    export: &T,
) -> Result<Option<Vec<u8>>, serde_json::Error> {
    let mut writer = LimitedWriter::new(MAX_EXPORT_BYTES);
    match serde_json::to_writer_pretty(&mut writer, export) {
        Ok(()) => Ok(Some(writer.bytes)),
        Err(_) if writer.exceeded => Ok(None),
        Err(error) => Err(error),
    }
}

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl LimitedWriter {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(buffer.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("export limit exceeded"));
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::LimitedWriter;

    #[test]
    fn bounds_artifact_serialization_writes() {
        let mut writer = LimitedWriter::new(3);
        let error = writer.write_all(b"1234").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert!(writer.exceeded);
        assert!(writer.bytes.is_empty());
    }
}
