use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use cpal::DeviceId;
use tempfile::NamedTempFile;
use toml_edit::{value, DocumentMut};

const OUTPUT_DEVICE_ID: &str = "output_device_id";

pub(super) struct Settings {
    path: PathBuf,
    document: DocumentMut,
}

impl Settings {
    pub(super) fn load() -> Result<Self, Box<dyn Error>> {
        let home = std::env::home_dir().ok_or("Cannot locate the home directory for settings")?;
        Self::read(home.join(".config/remote-studio/settings.toml"))
    }

    fn read(path: PathBuf) -> Result<Self, Box<dyn Error>> {
        let document = match fs::read_to_string(&path) {
            Ok(text) => text
                .parse()
                .map_err(|error| format!("Cannot parse {}: {error}", path.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => DocumentMut::new(),
            Err(error) => return Err(format!("Cannot read {}: {error}", path.display()).into()),
        };
        Ok(Self { path, document })
    }

    pub(super) fn output_device_id(&self) -> Result<Option<DeviceId>, Box<dyn Error>> {
        let Some(item) = self.document.get(OUTPUT_DEVICE_ID) else {
            return Ok(None);
        };
        let id = item.as_str().ok_or_else(|| {
            format!(
                "{OUTPUT_DEVICE_ID} in {} must be a string",
                self.path.display()
            )
        })?;
        let id = id.parse().map_err(|error| {
            format!(
                "Invalid {OUTPUT_DEVICE_ID} in {}: {error}",
                self.path.display()
            )
        })?;
        Ok(Some(id))
    }

    pub(super) fn save_output_device(&mut self, id: &DeviceId) -> Result<(), Box<dyn Error>> {
        self.document[OUTPUT_DEVICE_ID] = value(id.to_string());
        self.write()
            .map_err(|error| format!("Cannot save {}: {error}", self.path.display()).into())
    }

    fn write(&self) -> io::Result<()> {
        let directory = self.path.parent().expect("settings path has a directory");
        fs::create_dir_all(directory)?;
        let mut file = NamedTempFile::new_in(directory)?;
        write!(file, "{}", self.document)?;
        file.as_file().sync_all()?;
        file.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_settings_and_restores_the_exact_device_id() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(".config/remote-studio/settings.toml");
        let id: DeviceId = "coreaudio:output \"A\" \\ 1".parse().unwrap();
        let mut settings = Settings::read(path.clone()).unwrap();
        assert_eq!(settings.output_device_id().unwrap(), None);
        assert!(!path.exists());
        settings.save_output_device(&id).unwrap();
        assert_eq!(
            Settings::read(path).unwrap().output_device_id().unwrap(),
            Some(id)
        );
    }

    #[test]
    fn changing_the_device_preserves_other_settings_and_comments() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.toml");
        let other = "# Other settings\n[other]\nenabled = true\n";
        fs::write(
            &path,
            format!("output_device_id = 'coreaudio:old'\n\n{other}"),
        )
        .unwrap();
        let mut settings = Settings::read(path.clone()).unwrap();
        let id = "coreaudio:new".parse().unwrap();
        settings.save_output_device(&id).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains(other));
        assert_eq!(
            Settings::read(path).unwrap().output_device_id().unwrap(),
            Some(id)
        );
    }
}
