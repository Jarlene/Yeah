//! Persist Jaz traces inside Grok's owner-only session directories.
//! Session deletion removes this archive alongside the other session files.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};

use super::trace::TraceTurn;

const FILE_NAME: &str = "jaz-turns.jsonl";
const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;
const MAX_ARCHIVE_READ_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LOADED_TURNS: usize = 32;
const MAX_BINDING_BYTES: usize = 10 * 1024;

/// A read-only view of recent turns. This never contains a live REPL namespace.
#[derive(Default, Serialize)]
pub(super) struct Archive {
    turns: Vec<TraceTurn>,
    truncated: bool,
}

impl Archive {
    pub(super) fn turn_count(&self) -> usize {
        self.turns.len()
    }

    pub(super) fn truncated(&self) -> bool {
        self.truncated
    }

    /// Select a 1-based index in the loaded tail, or the latest turn.
    pub(super) fn steps_markdown(&self, turn: Option<usize>) -> Option<String> {
        self.selected(turn)
            .map(|(_, selected)| selected.steps_markdown())
    }

    /// Data-only view for binding one archived turn in the active REPL.
    pub(super) fn binding(&self, turn: Option<usize>) -> Value {
        let Some((index, selected)) = self.selected(turn) else {
            return Value::Null;
        };
        let as_value = |turn: &TraceTurn, trimmed: bool| {
            json!({
                "turn_index": index,
                "turn_count": self.turn_count(),
                "truncated": self.truncated || trimmed,
                "turn": turn
            })
        };
        let within_limit = |binding: &Value| binding.to_string().len() <= MAX_BINDING_BYTES;
        let full = as_value(selected, false);
        if within_limit(&full) {
            return full;
        }
        for (text, steps) in [(1024, 16), (512, 8), (256, 4), (128, 1)] {
            let preview = as_value(&selected.binding_preview(text, steps), true);
            if within_limit(&preview) {
                return preview;
            }
        }
        as_value(&selected.binding_preview(64, 0), true)
    }

    fn selected(&self, turn: Option<usize>) -> Option<(usize, &TraceTurn)> {
        let index = turn.unwrap_or(self.turn_count());
        self.turns
            .get(index.checked_sub(1)?)
            .map(|turn| (index, turn))
    }
}

/// Append one completed turn to a directory resolved by Grok's session storage.
pub(super) fn append(session_dir: &Path, turn: &TraceTurn) -> io::Result<()> {
    // Keep the live result intact while scrubbing the persisted copy, including
    // nested output values, model-generated source and tool observations.
    let mut archived = serde_json::to_value(turn).map_err(invalid_data)?;
    if let Some(fields) = archived.as_object_mut() {
        xai_grok_otel::redact_common::redact_metadata(fields);
        fields.insert("version".into(), json!(2));
    }
    let mut record = serde_json::to_vec(&archived).map_err(invalid_data)?;
    if record.len() > MAX_RECORD_BYTES {
        return Err(invalid_data(
            "Jaz archive turn exceeds the record size limit",
        ));
    }
    record.push(b'\n');

    let mut file = open_archive(session_dir, true)?;
    file.lock()?;
    let len = file.metadata()?.len();
    repair_partial_record(&mut file, len)?;
    file.write_all(&record)?;
    crate::session::storage::sync_file_durable(&file)?;
    if len == 0 {
        crate::session::storage::sync_dir_durable(session_dir)?;
    }
    Ok(())
}

pub(super) fn has_turns(session_dir: &Path) -> io::Result<bool> {
    match open_archive(session_dir, false) {
        Ok(file) => Ok(file.metadata()?.len() > 0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Read recent complete records from a directory resolved by Grok's session storage.
pub(super) fn load(session_dir: &Path) -> io::Result<Archive> {
    let mut file = match open_archive(session_dir, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Archive::default()),
        Err(error) => return Err(error),
    };
    file.lock_shared()?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(MAX_ARCHIVE_READ_BYTES);
    let skip_partial_first = if start != 0 {
        file.seek(SeekFrom::Start(start - 1))?;
        read_byte(&mut file)? != b'\n'
    } else {
        false
    };
    let mut bytes = Vec::new();
    file.take(length - start).read_to_end(&mut bytes)?;
    let mut truncated = start != 0;
    let Some(last_line_end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
        return Ok(Archive {
            truncated: truncated || !bytes.is_empty(),
            ..Archive::default()
        });
    };
    truncated |= last_line_end + 1 != bytes.len();
    bytes.truncate(last_line_end + 1);
    let mut records = bytes.split(|byte| *byte == b'\n');
    if skip_partial_first {
        records.next();
    }
    let mut records = records.rev().filter(|record| !record.is_empty());
    let mut turns = records
        .by_ref()
        .take(MAX_LOADED_TURNS)
        .map(|record| serde_json::from_slice(record).map_err(invalid_data))
        .collect::<io::Result<Vec<TraceTurn>>>()?;
    truncated |= records.next().is_some();
    turns.reverse();
    Ok(Archive { turns, truncated })
}

/// Recover a torn final record before appending. Complete records stay intact.
fn repair_partial_record(file: &mut File, length: u64) -> io::Result<()> {
    if length == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::End(-1))?;
    if read_byte(file)? == b'\n' {
        return Ok(());
    }
    let start = length.saturating_sub(MAX_RECORD_BYTES as u64 + 1);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(length - start).read_to_end(&mut tail)?;
    match tail.iter().rposition(|byte| *byte == b'\n') {
        Some(end) => file.set_len(start + end as u64 + 1),
        None if start == 0 => file.set_len(0),
        None => Err(invalid_data("Jaz archive has an oversized partial record")),
    }
}

fn read_byte(file: &mut File) -> io::Result<u8> {
    let mut byte = [0];
    file.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn invalid_data(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

#[cfg(unix)]
fn open_archive(session_dir: &Path, write: bool) -> io::Result<File> {
    use std::os::unix::fs::MetadataExt;

    use nix::fcntl::{OFlag, open, openat};
    use nix::sys::stat::Mode;

    let flags = OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
    let dir = File::from(open(
        session_dir,
        flags | OFlag::O_RDONLY | OFlag::O_DIRECTORY,
        Mode::empty(),
    )?);
    let owner = nix::unistd::geteuid().as_raw();
    let directory = dir.metadata()?;
    if directory.uid() != owner || directory.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Jaz archive requires an owner-only session directory",
        ));
    }
    let access = if write {
        OFlag::O_RDWR | OFlag::O_APPEND | OFlag::O_CREAT
    } else {
        OFlag::O_RDONLY
    };
    let file = File::from(openat(
        &dir,
        FILE_NAME,
        flags | access,
        Mode::S_IRUSR | Mode::S_IWUSR,
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != owner
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Jaz archive is not a private regular file",
        ));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_archive(session_dir: &Path, write: bool) -> io::Result<File> {
    use std::fs::{OpenOptions, symlink_metadata};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let dir = symlink_metadata(session_dir)?;
    if !dir.is_dir() || dir.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid_data(
            "Jaz archive session directory is a reparse point",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .append(write)
        .create(write)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(session_dir.join(FILE_NAME))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid_data("Jaz archive is not a regular file"));
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open_archive(_session_dir: &Path, _write: bool) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Jaz archive is unsupported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;

    use xai_grok_jaz::Event;

    use super::super::trace::Trace;
    use super::*;

    fn session_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }

    fn trace(input: &str, source: &str) -> Trace {
        let mut trace = Trace::default();
        trace.begin(input, false);
        trace.observe(&Event::CodeStarted {
            cell_id: 0,
            depth: 0,
            source: source.to_owned(),
        });
        trace.finish(Ok("finished"));
        trace
    }

    #[test]
    fn archive_scrubs_credentials_and_loads_pre_js_traces() {
        let dir = session_dir();
        let mut file = open_archive(dir.path(), true).unwrap();
        writeln!(
            file,
            "{}",
            json!({
                "input": "older",
                "manual": false,
                "steps": [{"depth": 0, "source": "old()", "outcome": null}],
                "result": null
            })
        )
        .unwrap();
        drop(file);
        let secret = "sk-CANARYabcdefghij1234567890";
        let current = trace(secret, &format!("tool('lookup', {{key: '{secret}'}})"));
        append(dir.path(), current.last().unwrap()).unwrap();
        let saved = load(dir.path()).unwrap();
        assert_eq!(saved.turn_count(), 2);
        assert!(saved.steps_markdown(Some(1)).unwrap().contains("old()"));
        assert!(!saved.binding(None).to_string().contains(secret));
        assert!(current.last_steps().contains(secret));
    }

    #[test]
    fn persists_recent_turns_without_replaying_them() {
        let dir = session_dir();
        assert!(!has_turns(dir.path()).unwrap());
        assert_eq!(load(dir.path()).unwrap().turn_count(), 0);

        for index in 0..=MAX_LOADED_TURNS {
            let input = format!("prompt {index}");
            let source = format!("cell_{index}()");
            append(dir.path(), trace(&input, &source).last().unwrap()).unwrap();
        }
        assert!(has_turns(dir.path()).unwrap());
        let archive = load(dir.path()).unwrap();
        assert_eq!(archive.turn_count(), MAX_LOADED_TURNS);
        assert!(archive.truncated());
        let data = serde_json::to_value(&archive).unwrap();
        assert_eq!(data["turns"][0]["input"], "prompt 1");
        assert!(
            archive
                .steps_markdown(None)
                .unwrap()
                .contains(&format!("cell_{MAX_LOADED_TURNS}()"))
        );
        assert!(
            archive
                .steps_markdown(Some(1))
                .unwrap()
                .contains("cell_1()")
        );
        assert!(archive.steps_markdown(Some(0)).is_none());
        assert!(archive.steps_markdown(Some(MAX_LOADED_TURNS + 1)).is_none());
        let binding = archive.binding(Some(1));
        assert_eq!(binding["turn_index"], 1);
        assert_eq!(binding["turn"]["steps"][0]["source"], "cell_1()");
    }

    #[test]
    fn caps_binding_size_without_discarding_the_latest_cell() {
        let mut trace = trace("long", "first()");
        for cell_id in 1..=28 {
            trace.observe(&Event::CodeStarted {
                cell_id,
                depth: 0,
                source: format!("latest() {}", "\"é\n".repeat(6_000)),
            });
        }
        let archive = Archive {
            turns: vec![trace.last().unwrap().clone()],
            truncated: false,
        };
        let binding = archive.binding(None);
        assert_eq!(binding["truncated"], true);
        assert!(binding.to_string().len() <= MAX_BINDING_BYTES);
        assert!(
            binding["turn"]["steps"][0]["source"]
                .as_str()
                .unwrap()
                .starts_with("latest() ")
        );
    }

    #[test]
    fn ignores_then_recovers_a_partial_final_line() {
        let dir = session_dir();
        let first = trace("first", "first()");
        append(dir.path(), first.last().unwrap()).unwrap();
        OpenOptions::new()
            .append(true)
            .open(dir.path().join(FILE_NAME))
            .unwrap()
            .write_all(b"{\"torn")
            .unwrap();
        let archived = load(dir.path()).unwrap();
        assert_eq!(archived.turn_count(), 1);
        assert!(archived.truncated());

        let second = trace("second", "second()");
        append(dir.path(), second.last().unwrap()).unwrap();
        let archived = load(dir.path()).unwrap();
        assert_eq!(archived.turn_count(), 2);
        assert!(!archived.truncated());
        assert!(archived.steps_markdown(None).unwrap().contains("second()"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_and_hardlink_archives_without_touching_target() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let destination = session_dir();
        let other = session_dir();
        append(other.path(), trace("outside", "outside()").last().unwrap()).unwrap();
        let target = other.path().join(FILE_NAME);
        let target_data = fs::read(&target).unwrap();
        let archive_name = destination.path().join(FILE_NAME);
        let trace = trace("local", "local()");
        for hard in [false, true] {
            if hard {
                fs::hard_link(&target, &archive_name).unwrap();
            } else {
                symlink(&target, &archive_name).unwrap();
            }
            assert!(load(destination.path()).is_err());
            assert!(append(destination.path(), trace.last().unwrap()).is_err());
            assert_eq!(fs::read(&target).unwrap(), target_data);
            fs::remove_file(&archive_name).unwrap();
        }
        let linked_dir = destination.path().join("linked");
        symlink(other.path(), &linked_dir).unwrap();
        assert!(load(&linked_dir).is_err());
        assert!(append(&linked_dir, trace.last().unwrap()).is_err());
    }
}
