use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: &[u8; 8] = b"OMSWAL01";
const MAX_RECORD: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    New(u64),
    Duplicate(u64),
}

pub struct Record {
    pub command_id: u64,
    pub command: Vec<u8>,
    pub events: Vec<(i32, Vec<u8>)>,
}

pub struct ExecutionLog {
    file: File,
    generation: u64,
    offsets: Vec<u64>,
    commands: HashMap<u64, u64>,
    poisoned: bool,
}

impl ExecutionLog {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.try_lock().map_err(io::Error::from)?;
        if file.metadata()?.len() == 0 {
            let generation = (uuid::Uuid::new_v4().as_u128() as u64).max(1);
            file.write_all(MAGIC)?;
            file.write_all(&generation.to_le_bytes())?;
            file.sync_all()?;
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            File::open(parent)?.sync_all()?;
            file.rewind()?;
        }

        let mut magic = [0; MAGIC.len()];
        file.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(invalid("invalid matcher journal format"));
        }
        let generation = u64::from_le_bytes(read_array(&mut file)?);
        if generation == 0 {
            return Err(invalid("invalid matcher generation"));
        }
        let mut journal = Self {
            file,
            generation,
            offsets: Vec::new(),
            commands: HashMap::new(),
            poisoned: false,
        };
        journal.recover_prefix()?;
        Ok(journal)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn last_sequence(&self) -> u64 {
        self.offsets.len() as u64
    }

    pub fn sequence_for(&self, command_id: u64) -> Option<u64> {
        self.commands.get(&command_id).copied()
    }

    pub fn read(&mut self, sequence: u64) -> io::Result<Record> {
        let index = sequence
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok());
        let offset = index
            .and_then(|index| self.offsets.get(index))
            .copied()
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "unknown execution sequence"))?;
        self.file.seek(SeekFrom::Start(offset))?;
        read_record(&mut self.file)
    }

    /// Commit one input and all its outputs before exposing any effect.
    pub fn commit(
        &mut self,
        command_id: u64,
        command: &[u8],
        events: &[(i32, &[u8])],
    ) -> io::Result<Outcome> {
        if self.poisoned {
            return Err(io::Error::other(
                "matcher journal needs recovery after a write error",
            ));
        }
        if command_id == 0 {
            return Err(invalid("empty matcher command ID"));
        }
        if let Some(sequence) = self.sequence_for(command_id) {
            if self.read(sequence)?.command != command {
                return Err(invalid(
                    "matcher command ID is already bound to a different input",
                ));
            }
            return Ok(Outcome::Duplicate(sequence));
        }

        let body = encode(command_id, command, events)?;
        let offset = self.file.seek(SeekFrom::End(0))?;
        self.poisoned = true;
        self.file.write_all(&(body.len() as u32).to_le_bytes())?;
        self.file.write_all(&Sha256::digest(&body))?;
        self.file.write_all(&body)?;
        self.file.sync_data()?;
        self.poisoned = false;

        self.offsets.push(offset);
        let sequence = self.last_sequence();
        self.commands.insert(command_id, sequence);
        Ok(Outcome::New(sequence))
    }

    fn recover_prefix(&mut self) -> io::Result<()> {
        let end = self.file.metadata()?.len();
        loop {
            let offset = self.file.stream_position()?;
            if offset == end {
                break;
            }
            match read_record(&mut self.file) {
                Ok(record) => {
                    self.offsets.push(offset);
                    let previous = self
                        .commands
                        .insert(record.command_id, self.last_sequence());
                    if previous.is_some() {
                        return Err(invalid("duplicate command ID in matcher journal"));
                    }
                }
                Err(error) if error.kind() == ErrorKind::UnexpectedEof => {
                    self.file.set_len(offset)?;
                    self.file.sync_data()?;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

fn encode(command_id: u64, command: &[u8], events: &[(i32, &[u8])]) -> io::Result<Vec<u8>> {
    let size = 16_usize
        .checked_add(command.len())
        .and_then(|total| {
            events.iter().try_fold(total, |size, (_, event)| {
                size.checked_add(8)?.checked_add(event.len())
            })
        })
        .filter(|size| *size <= MAX_RECORD)
        .ok_or_else(|| invalid("matcher journal record exceeds size limit"))?;
    let mut body = Vec::with_capacity(size);
    body.extend_from_slice(&command_id.to_le_bytes());
    body.extend_from_slice(&(command.len() as u32).to_le_bytes());
    body.extend_from_slice(&(events.len() as u32).to_le_bytes());
    body.extend_from_slice(command);
    for (stream, event) in events {
        body.extend_from_slice(&stream.to_le_bytes());
        body.extend_from_slice(&(event.len() as u32).to_le_bytes());
        body.extend_from_slice(event);
    }
    Ok(body)
}

fn read_record(file: &mut File) -> io::Result<Record> {
    let len = u32::from_le_bytes(read_array(&mut *file)?) as usize;
    if !(16..=MAX_RECORD).contains(&len) {
        return Err(invalid("invalid matcher journal record length"));
    }
    let expected: [u8; 32] = read_array(&mut *file)?;
    let mut body = vec![0; len];
    file.read_exact(&mut body)?;
    if Sha256::digest(&body)[..] != expected {
        return Err(invalid("matcher journal checksum mismatch"));
    }
    // Decode errors on a complete record are corruption, not a torn write.
    decode(&body).map_err(|_| invalid("invalid matcher journal record"))
}

fn decode(mut bytes: &[u8]) -> io::Result<Record> {
    let command_id = u64::from_le_bytes(read_array(&mut bytes)?);
    let command_len = u32::from_le_bytes(read_array(&mut bytes)?) as usize;
    let event_count = u32::from_le_bytes(read_array(&mut bytes)?) as usize;
    if command_id == 0 || command_len > bytes.len() || event_count > (bytes.len() - command_len) / 8
    {
        return Err(invalid("malformed matcher journal record"));
    }
    let (command, remaining) = bytes.split_at(command_len);
    bytes = remaining;
    let mut events = Vec::with_capacity(event_count);
    for _ in 0..event_count {
        let stream = i32::from_le_bytes(read_array(&mut bytes)?);
        let length = u32::from_le_bytes(read_array(&mut bytes)?) as usize;
        if length > bytes.len() {
            return Err(invalid("malformed matcher journal event"));
        }
        let (event, remaining) = bytes.split_at(length);
        events.push((stream, event.to_vec()));
        bytes = remaining;
    }
    if !bytes.is_empty() {
        return Err(invalid("extra data in matcher journal record"));
    }
    Ok(Record {
        command_id,
        command: command.to_vec(),
        events,
    })
}

fn read_array<const N: usize>(mut reader: impl Read) -> io::Result<[u8; N]> {
    let mut buffer = [0; N];
    reader.read_exact(&mut buffer)?;
    Ok(buffer)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}
