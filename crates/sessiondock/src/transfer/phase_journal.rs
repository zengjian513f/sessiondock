//! After publishing starts only the phase, error and ownership sequence of
//! this operation change. Keep a handle to that committed journal so later
//! phases can carry forward its serialized payload.
use super::{Operation, TransferError, TransferService, persist, persist_record};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

#[derive(Serialize)]
struct Tail<'a> {
    phase: &'a str,
    error: Option<&'a str>,
    ownership_sequence: u64,
}

fn tail(op: &Operation) -> Vec<u8> {
    let mut tail = serde_json::to_vec(&Tail {
        phase: &op.phase,
        error: op.error.as_deref(),
        ownership_sequence: op.ownership_sequence,
    })
    .expect("journal phase fields serialize");
    tail[0] = b',';
    tail.push(b'\n');
    tail
}

pub(super) struct PhaseJournal {
    source: Option<(File, u64)>,
}

impl PhaseJournal {
    pub(super) fn start(service: &TransferService, op: &Operation) -> Result<Self, TransferError> {
        let path = service.directory.join(&op.id).join("operation.json");
        let source = persist_record(&path, op, true)?.and_then(|mut file| {
            let expected = tail(op);
            let prefix = file
                .metadata()
                .ok()?
                .len()
                .checked_sub(expected.len() as u64)?;
            file.seek(SeekFrom::Start(prefix)).ok()?;
            let mut actual = vec![0; expected.len()];
            file.read_exact(&mut actual).ok()?;
            (actual == expected).then_some((file, prefix))
        });
        service.remember_links(op);
        service.save_journal_index(op);
        Ok(Self { source })
    }

    pub(super) fn save(
        &mut self,
        service: &TransferService,
        op: &Operation,
    ) -> Result<(), TransferError> {
        let path = service.directory.join(&op.id).join("operation.json");
        let temp = path.with_extension("tmp");
        let progress = super::super::progress::Task::new("保存迁移记录", "bytes", None);
        if let Some((source, prefix)) = &mut self.source
            && let Ok(file) = write_phase(&temp, source, *prefix, &tail(op), &progress)
        {
            // Same durability boundary as persist: sync the complete temp file,
            // atomically replace operation.json, then sync its directory.
            file.sync_all()?;
            fs::rename(temp, &path)?;
            File::open(path.parent().unwrap())?.sync_all()?;
        } else {
            drop(progress);
            self.source = None;
            persist(&path, op)?;
        }
        service.remember_links(op);
        service.save_journal_index(op);
        Ok(())
    }
}

fn write_phase(
    path: &Path,
    source: &mut File,
    prefix: u64,
    tail: &[u8],
    progress: &super::super::progress::Task,
) -> io::Result<File> {
    let mut output = File::create(path)?;
    #[cfg(target_os = "linux")]
    let cloned = rustix::fs::ioctl_ficlone(&output, &*source).is_ok();
    #[cfg(not(target_os = "linux"))]
    let cloned = false;
    if cloned {
        output.seek(SeekFrom::Start(prefix))?;
    } else {
        source.seek(SeekFrom::Start(0))?;
        let mut writer = BufWriter::new(output);
        let copied = io::copy(&mut source.take(prefix), &mut writer)?;
        if copied != prefix {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        progress.add(copied);
        output = writer.into_inner().map_err(|error| error.into_error())?;
    }
    output.write_all(tail)?;
    progress.add(tail.len() as u64);
    output.set_len(prefix + tail.len() as u64)?;
    Ok(output)
}
