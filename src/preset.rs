use std::fs::{self, File};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

pub(super) fn open_for_editing(path: &Path) -> io::Result<(Option<&Path>, PathBuf)> {
    match path.symlink_metadata() {
        Ok(_) => Ok((Some(path), path.canonicalize()?)),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("vstpreset")) =>
        {
            Ok((None, new_path(path)?))
        }
        Err(error) => Err(error),
    }
}

pub(super) fn new_path(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The path must include a file name",
        )
    })?;
    let directory = parent_directory(path).canonicalize()?;
    if !directory.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "The preset's parent path must be a directory",
        ));
    }
    Ok(directory.join(name))
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(super) fn save(
    path: &Path,
    export: impl FnOnce(&Path) -> io::Result<()>,
    input: Option<impl BufRead>,
    output: &mut impl Write,
) -> io::Result<()> {
    let parent = parent_directory(path);
    let draft = NamedTempFile::new_in(parent)?;
    export(draft.path())?;
    let Some(previous) = read_existing(path)? else {
        draft.as_file().sync_all()?;
        draft.persist_noclobber(path).map_err(|error| error.error)?;
        writeln!(output, "Saved preset {}", path.display())?;
        return output.flush();
    };

    let current = fs::read(draft.path())?;
    if same_state(&previous, &current) {
        writeln!(output, "Preset {} is unchanged", path.display())?;
        return output.flush();
    }
    let Some(mut input) = input else {
        writeln!(
            output,
            "Kept preset {}; overwriting requires an interactive terminal",
            path.display()
        )?;
        return output.flush();
    };
    write!(output, "Overwrite preset \"{}\"? [y/N] ", path.display())?;
    output.flush()?;
    let mut reply = String::new();
    input.read_line(&mut reply)?;
    if !reply.trim().eq_ignore_ascii_case("y") {
        return Ok(());
    }

    draft.as_file().sync_all()?;
    // Serialize replacements in this directory and recheck after waiting for the user.
    let directory = File::open(parent)?;
    rustix::fs::flock(&directory, rustix::fs::FlockOperation::LockExclusive)?;
    if read_existing(path)?.as_deref() != Some(&previous) {
        return Err(io::Error::other(
            "The preset changed while awaiting confirmation; it was left in place",
        ));
    }
    let backup = backup(parent, path, &previous)?;
    draft.persist(path).map_err(|error| error.error)?;
    writeln!(
        output,
        "Saved preset {} (backup: {})",
        path.display(),
        backup.display()
    )?;
    output.flush()
}

fn read_existing(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => fs::read(path).map(Some),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The preset path must refer to a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn backup(parent: &Path, path: &Path, previous: &[u8]) -> io::Result<PathBuf> {
    let mut draft = NamedTempFile::new_in(parent)?;
    draft.write_all(previous)?;
    draft.as_file().sync_all()?;

    let mut base = path.as_os_str().to_owned();
    base.push(".bak");
    let mut candidate = PathBuf::from(&base);
    let mut index = 0;
    loop {
        match draft.persist_noclobber(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                draft = error.file;
                index += 1;
                let mut numbered = base.clone();
                numbered.push(format!(".{index}"));
                candidate = numbered.into();
            }
            Err(error) => return Err(error.error),
        }
    }
}

fn same_state(previous: &[u8], current: &[u8]) -> bool {
    match (PresetState::read(previous), PresetState::read(current)) {
        (Some(previous), Some(current)) => {
            previous.class_id.eq_ignore_ascii_case(current.class_id)
                && previous.component == current.component
                && previous.controller == current.controller
        }
        _ => false,
    }
}

struct PresetState<'a> {
    class_id: &'a [u8],
    component: &'a [u8],
    controller: Option<&'a [u8]>,
}

impl<'a> PresetState<'a> {
    /// Extract just the stored VST3 state; other hosts may add metadata or move the chunks.
    fn read(bytes: &'a [u8]) -> Option<Self> {
        const HEADER_SIZE: usize = 48;
        const ENTRY_SIZE: usize = 20;
        let header = bytes.get(..HEADER_SIZE)?;
        if &header[..8] != b"VST3\x01\0\0\0" {
            return None;
        }
        let class_id = &header[8..40];
        let list_offset = offset(&header[40..])?;
        let body = bytes.get(HEADER_SIZE..list_offset)?;
        let list = bytes.get(list_offset..)?;
        if list.get(..4)? != b"List" {
            return None;
        }
        let count = u32::from_le_bytes(list.get(4..8)?.try_into().ok()?) as usize;
        let entries = list.get(8..)?.get(..count.checked_mul(ENTRY_SIZE)?)?;
        let mut component = None;
        let mut controller = None;
        for entry in entries.chunks_exact(ENTRY_SIZE) {
            let state = match &entry[..4] {
                b"Comp" => &mut component,
                b"Cont" => &mut controller,
                _ => continue,
            };
            let start = offset(&entry[4..12])?.checked_sub(HEADER_SIZE)?;
            let size = offset(&entry[12..])?;
            let chunk = body.get(start..start.checked_add(size)?)?;
            if state.replace(chunk).is_some() {
                return None;
            }
        }
        Some(Self {
            class_id,
            component: component?,
            controller,
        })
    }
}

fn offset(bytes: &[u8]) -> Option<usize> {
    usize::try_from(i64::from_le_bytes(bytes.try_into().ok()?)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_the_editor_with_the_same_path_for_loading_and_saving() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("piano.VSTPRESET");
        let target = directory
            .path()
            .canonicalize()
            .unwrap()
            .join("piano.VSTPRESET");

        assert_eq!(open_for_editing(&path).unwrap(), (None, target.clone()));
        assert!(!path.exists());
        fs::write(&path, b"existing preset").unwrap();
        assert_eq!(
            open_for_editing(&path).unwrap(),
            (Some(path.as_path()), target.clone())
        );

        let link = directory.path().join("alias.vstpreset");
        symlink(&path, &link).unwrap();
        assert_eq!(
            open_for_editing(&link).unwrap(),
            (Some(link.as_path()), target)
        );
    }

    #[test]
    fn rejects_missing_native_presets_and_missing_parent_directories() {
        let directory = tempfile::tempdir().unwrap();
        for name in ["piano.ivdesign", "missing/piano.vstpreset"] {
            assert_eq!(
                open_for_editing(&directory.path().join(name))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::NotFound
            );
        }
    }

    fn vstpreset(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut bytes = b"VST3\x01\0\0\0".to_vec();
        bytes.extend_from_slice(b"0123456789ABCDEF0123456789ABCDEF");
        bytes.extend_from_slice(&[0; 8]);
        let mut list = b"List".to_vec();
        list.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        for (id, data) in chunks {
            list.extend_from_slice(*id);
            list.extend_from_slice(&(bytes.len() as i64).to_le_bytes());
            list.extend_from_slice(&(data.len() as i64).to_le_bytes());
            bytes.extend_from_slice(data);
        }
        let list_offset = bytes.len() as i64;
        bytes[40..48].copy_from_slice(&list_offset.to_le_bytes());
        bytes.extend(list);
        bytes
    }

    #[test]
    fn compares_state_independently_of_metadata_and_chunk_order() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("piano.vstpreset");
        let previous = vstpreset(&[(b"Cont", b"ui"), (b"Meta", b"name"), (b"Comp", b"piano")]);
        let current = vstpreset(&[(b"Comp", b"piano"), (b"Cont", b"ui")]);
        fs::write(&path, &previous).unwrap();

        let mut output = Vec::new();
        save(
            &path,
            |path| fs::write(path, current),
            Some(&b"y\n"[..]),
            &mut output,
        )
        .unwrap();
        assert!(String::from_utf8(output).unwrap().contains("unchanged"));
        assert_eq!(fs::read(&path).unwrap(), previous);
        assert!(!directory.path().join("piano.vstpreset.bak").exists());
    }

    #[test]
    fn saves_new_presets_and_keeps_each_confirmed_backup() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("piano.vstpreset");
        let first = vstpreset(&[(b"Comp", b"piano")]);
        let second = vstpreset(&[(b"Comp", b"piano"), (b"Cont", b"ui")]);
        let third = vstpreset(&[(b"Comp", b"quieter"), (b"Cont", b"ui")]);

        save(
            &path,
            |path| fs::write(path, &first),
            None::<&[u8]>,
            &mut io::sink(),
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), first);
        for bytes in [&second, &third] {
            let mut output = Vec::new();
            save(
                &path,
                |path| fs::write(path, bytes),
                Some(&b"y\n"[..]),
                &mut output,
            )
            .unwrap();
            assert!(String::from_utf8(output).unwrap().contains("[y/N]"));
            assert_eq!(fs::read(&path).unwrap(), *bytes);
        }
        assert_eq!(
            fs::read(directory.path().join("piano.vstpreset.bak")).unwrap(),
            first
        );
        assert_eq!(
            fs::read(directory.path().join("piano.vstpreset.bak.1")).unwrap(),
            second
        );
    }

    #[test]
    fn keeps_existing_presets_without_explicit_confirmation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("piano.vstpreset");
        let previous = vstpreset(&[(b"Comp", b"piano")]);
        let current = vstpreset(&[(b"Comp", b"quieter")]);
        fs::write(&path, &previous).unwrap();

        for reply in [None, Some(&b""[..]), Some(&b"\n"[..]), Some(&b"n\n"[..])] {
            save(
                &path,
                |path| fs::write(path, &current),
                reply,
                &mut io::sink(),
            )
            .unwrap();
            assert_eq!(fs::read(&path).unwrap(), previous);
            assert!(!directory.path().join("piano.vstpreset.bak").exists());
        }
    }

    #[test]
    fn keeps_the_original_if_the_backup_cannot_be_written() {
        let directory = tempfile::tempdir().unwrap();
        // The preset name fits on macOS, but adding ".bak" exceeds NAME_MAX.
        let path = directory.path().join("a".repeat(255));
        let previous = vstpreset(&[(b"Comp", b"piano")]);
        fs::write(&path, &previous).unwrap();

        let result = save(
            &path,
            |path| fs::write(path, vstpreset(&[(b"Comp", b"quieter")])),
            Some(&b"y\n"[..]),
            &mut io::sink(),
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), previous);
    }

    #[test]
    fn rejects_overwrite_if_another_writer_changed_the_preset_during_confirmation() {
        struct ChangeAtPrompt<'a>(&'a Path);

        impl Write for ChangeAtPrompt<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                fs::write(self.0, b"another writer")
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("piano.vstpreset");
        fs::write(&path, vstpreset(&[(b"Comp", b"piano")])).unwrap();
        let error = save(
            &path,
            |path| fs::write(path, vstpreset(&[(b"Comp", b"quieter")])),
            Some(&b"y\n"[..]),
            &mut ChangeAtPrompt(&path),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("changed while awaiting confirmation"));
        assert_eq!(fs::read(&path).unwrap(), b"another writer");
        assert!(!directory.path().join("piano.vstpreset.bak").exists());
    }
}
