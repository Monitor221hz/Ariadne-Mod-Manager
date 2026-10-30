use std::process::Command;
use std::{env, io};

use camino::Utf8PathBuf;
use freedesktop_desktop_entry::{DesktopEntry, GenericEntry};

const SCHEME_HANDLER: &str = "x-scheme-handler/nxm";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssociationStatus {
    Unregistered,
    Incomplete,
    Registered,
    Overridden,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssociationState {
    pub status: AssociationStatus,

    pub default_handler: Option<String>,
    pub desktop_file_present: bool,
}

pub struct NxmRegistrationOptions {
    pub application_name: String,
    pub application_description: String,
    pub executable_path: Utf8PathBuf,
}

impl NxmRegistrationOptions {
    pub fn desktop_file_id(&self) -> String {
        format!("{}.desktop", self.application_name.to_lowercase())
    }

    pub fn exec_line(&self) -> String {
        format!("\"{}\" download --nxm %u", self.executable_path)
    }
}

pub struct NxmRegistration {
    options: NxmRegistrationOptions,
    data_dir: Option<Utf8PathBuf>,
    config_dir: Option<Utf8PathBuf>,
}

impl NxmRegistration {
    pub fn new() -> io::Result<NxmRegistration> {
        let exe_path = env::current_exe()
            .and_then(|p| Utf8PathBuf::try_from(p).map_err(|e| std::io::Error::other(e)))?;
        let options = NxmRegistrationOptions {
            application_name: "Ariadne".into(),
            application_description: "Linux and Windows mod manager for various PC games.".into(),
            executable_path: exe_path,
        };
        Ok(NxmRegistration::with_options(options))
    }

    pub fn with_options(options: NxmRegistrationOptions) -> Self {
        Self {
            options,
            data_dir: None,
            config_dir: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_dirs(
        options: NxmRegistrationOptions,
        data_dir: Utf8PathBuf,
        config_dir: Utf8PathBuf,
    ) -> Self {
        Self {
            options,
            data_dir: Some(data_dir),
            config_dir: Some(config_dir),
        }
    }

    pub fn register(&self) -> io::Result<()> {
        let desktop_path = self.desktop_file_path();
        if let Some(parent) = desktop_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let contents = format!(
            "[Desktop Entry]\nType=Application\nName={}\nComment={}\nExec={}\nMimeType={};\nNoDisplay=true\n",
            self.options.application_name,
            self.options.application_description,
            self.options.exec_line(),
            SCHEME_HANDLER,
        );
        std::fs::write(&desktop_path, contents)?;

        let output = self
            .xdg_mime(&["default", &self.options.desktop_file_id(), SCHEME_HANDLER])
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "xdg-mime default failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        self.refresh_desktop_database();
        Ok(())
    }

    pub fn unregister(&self) -> io::Result<()> {
        if self.state().default_handler.as_deref() == Some(self.options.desktop_file_id().as_str())
        {
            self.clear_default_from_mimeapps()?;
        }

        match std::fs::remove_file(self.desktop_file_path()) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }

        self.refresh_desktop_database();
        Ok(())
    }

    fn default_handler(&self) -> Option<String> {
        let entry = GenericEntry::from_path(self.mimeapps_list_path()).ok()?;
        let value = entry.group("Default Applications")?.entry(SCHEME_HANDLER)?;
        value
            .split(';')
            .find(|handler| !handler.is_empty())
            .map(str::to_string)
    }

    fn clear_default_from_mimeapps(&self) -> io::Result<()> {
        let path = self.mimeapps_list_path();
        let contents = match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };

        let our_id = self.options.desktop_file_id();
        let mut in_default_applications = false;
        let mut out: Vec<String> = Vec::new();
        for line in contents.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_default_applications = trimmed == "[Default Applications]";
                out.push(line.to_string());
                continue;
            }
            if in_default_applications
                && let Some((key, value)) = line.split_once('=')
                && key.trim() == SCHEME_HANDLER
            {
                let kept: Vec<&str> = value
                    .split(';')
                    .filter(|entry| !entry.is_empty() && *entry != our_id)
                    .collect();
                if !kept.is_empty() {
                    out.push(format!("{SCHEME_HANDLER}={};", kept.join(";")));
                }
                continue;
            }
            out.push(line.to_string());
        }

        let mut serialized = out.join("\n");
        if contents.ends_with('\n') && !serialized.is_empty() {
            serialized.push('\n');
        }
        std::fs::write(&path, serialized)
    }

    pub fn state(&self) -> AssociationState {
        let default_handler = self.default_handler();

        let expected_exec = self.options.exec_line();
        let desktop_file_present =
            DesktopEntry::from_path(self.desktop_file_path(), None::<&[&str]>)
                .map(|entry| entry.exec() == Some(expected_exec.as_str()))
                .unwrap_or(false);

        let our_id = self.options.desktop_file_id();
        let status = match (default_handler.as_deref(), desktop_file_present) {
            (Some(handler), true) if handler == our_id => AssociationStatus::Registered,
            (Some(handler), _) if handler != our_id => AssociationStatus::Overridden,
            (None, false) => AssociationStatus::Unregistered,
            _ => AssociationStatus::Incomplete,
        };

        AssociationState {
            status,
            default_handler,
            desktop_file_present,
        }
    }

    pub fn diagnostic_report(&self) -> String {
        let state = self.state();
        format!(
            "NXM protocol registration\nstatus: {:?}\nexpected desktop id: {}\nexpected exec line: {}\nactual default handler: {}\ndesktop file: {} ({})\nmimeapps.list: {}",
            state.status,
            self.options.desktop_file_id(),
            self.options.exec_line(),
            state.default_handler.as_deref().unwrap_or("<none>"),
            self.desktop_file_path(),
            if state.desktop_file_present {
                "present"
            } else {
                "missing or stale"
            },
            self.mimeapps_list_path(),
        )
    }

    fn desktop_file_path(&self) -> Utf8PathBuf {
        self.data_dir()
            .join("applications")
            .join(self.options.desktop_file_id())
    }

    fn mimeapps_list_path(&self) -> Utf8PathBuf {
        self.config_dir().join("mimeapps.list")
    }

    fn data_dir(&self) -> Utf8PathBuf {
        match &self.data_dir {
            Some(dir) => dir.clone(),
            None => dirs::data_dir()
                .and_then(|dir| Utf8PathBuf::from_path_buf(dir).ok())
                .expect("could not determine XDG data directory"),
        }
    }

    fn config_dir(&self) -> Utf8PathBuf {
        match &self.config_dir {
            Some(dir) => dir.clone(),
            None => dirs::config_dir()
                .and_then(|dir| Utf8PathBuf::from_path_buf(dir).ok())
                .expect("could not determine XDG config directory"),
        }
    }

    fn xdg_mime(&self, args: &[&str]) -> Command {
        let mut command = Command::new("xdg-mime");
        command.args(args);
        if let Some(dir) = &self.data_dir {
            command.env("XDG_DATA_HOME", dir);
        }
        if let Some(dir) = &self.config_dir {
            command.env("XDG_CONFIG_HOME", dir);
        }
        command
    }

    fn refresh_desktop_database(&self) {
        let _ = Command::new("update-desktop-database")
            .arg(self.data_dir().join("applications"))
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{TempDir, tempdir};

    fn xdg_mime_available() -> bool {
        Command::new("xdg-mime").arg("--help").output().is_ok()
    }

    fn options() -> NxmRegistrationOptions {
        NxmRegistrationOptions {
            application_name: "Ariadne".into(),
            application_description: "Test mod manager".into(),
            executable_path: Utf8PathBuf::from("/usr/bin/ariadne"),
        }
    }

    fn utf8(dir: &TempDir) -> Utf8PathBuf {
        Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap()
    }

    #[test]
    fn xdg_registration_lifecycle() {
        if !xdg_mime_available() {
            eprintln!("xdg-mime not available, skipping");
            return;
        }
        let data = tempdir().unwrap();
        let config = tempdir().unwrap();
        let data_dir = utf8(&data);
        let config_dir = utf8(&config);
        let registration =
            NxmRegistration::with_dirs(options(), data_dir.clone(), config_dir.clone());
        let id = registration.options.desktop_file_id();
        let desktop_path = data_dir.join("applications").join(&id);

        let state = registration.state();
        assert_eq!(state.status, AssociationStatus::Unregistered);
        assert_eq!(state.default_handler, None);

        registration.register().unwrap();
        assert!(desktop_path.exists());
        let contents = std::fs::read_to_string(&desktop_path).unwrap();
        assert!(contents.contains("MimeType=x-scheme-handler/nxm;"));
        assert!(contents.contains(&registration.options.exec_line()));
        let state = registration.state();
        assert_eq!(state.status, AssociationStatus::Registered);
        assert_eq!(state.default_handler.as_deref(), Some(id.as_str()));

        std::fs::remove_file(&desktop_path).unwrap();
        assert_eq!(registration.state().status, AssociationStatus::Incomplete);

        registration.register().unwrap();
        let override_ok = Command::new("xdg-mime")
            .args(["default", "other.desktop", SCHEME_HANDLER])
            .env("XDG_DATA_HOME", &data_dir)
            .env("XDG_CONFIG_HOME", &config_dir)
            .status()
            .unwrap()
            .success();
        assert!(override_ok);
        assert_eq!(registration.state().status, AssociationStatus::Overridden);
        registration.unregister().unwrap();
        let state = registration.state();
        assert_eq!(state.status, AssociationStatus::Overridden);
        assert_eq!(state.default_handler.as_deref(), Some("other.desktop"));

        registration.register().unwrap();
        assert_eq!(registration.state().status, AssociationStatus::Registered);
        registration.unregister().unwrap();
        let state = registration.state();
        assert_eq!(state.status, AssociationStatus::Unregistered);
        assert_eq!(state.default_handler, None);
        assert!(!desktop_path.exists());
    }
}
