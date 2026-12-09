use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

pub(super) fn path_for(wal: &Path) -> PathBuf {
    wal.with_added_extension("position")
}

pub(super) struct Position(File);

impl Position {
    pub(super) fn create(wal: &Path, identity: &[u8; 40], initial: u64) -> io::Result<Self> {
        let mut file = File::create_new(path_for(wal))?;
        file.write_all(identity)?;
        let position = Self(file);
        position.publish(initial)?;
        position.finish()?;
        Ok(position)
    }

    pub(super) fn open(wal: &Path, identity: &[u8; 40]) -> io::Result<Option<Self>> {
        let file = match File::open(path_for(wal)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        Ok(Some(Self::checked(file, identity)?))
    }

    pub(super) fn open_writer(wal: &Path, identity: &[u8; 40]) -> io::Result<Self> {
        let file = File::options().read(true).write(true).open(path_for(wal))?;
        Self::checked(file, identity)
    }

    fn checked(file: File, identity: &[u8; 40]) -> io::Result<Self> {
        let mut found = [0; 40];
        file.read_exact_at(&mut found, 0)?;
        if &found != identity { return Err(super::invalid("WAL position history mismatch")); }
        Ok(Self(file))
    }

    pub(super) fn publish(&self, seq: u64) -> io::Result<()> {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&seq.to_le_bytes());
        bytes[8..].copy_from_slice(&(!seq).to_le_bytes());
        self.0.write_all_at(&bytes, 40)
    }

    pub(super) fn current(&self) -> io::Result<u64> {
        let mut bytes = [0; 16];
        // A concurrent position update may briefly expose a partial pair.
        for attempt in 0..3 {
            self.0.read_exact_at(&mut bytes, 40)?;
            let seq = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            let check = u64::from_le_bytes(bytes[8..].try_into().unwrap());
            if seq == !check { return Ok(seq); }
            if attempt < 2 { std::thread::sleep(std::time::Duration::from_millis(1)); }
        }
        Err(super::invalid("invalid WAL durable position"))
    }

    pub(super) fn finish(&self) -> io::Result<()> { self.0.sync_data() }
}
