use std::env;
use std::io;

use camino::{Utf8Path, Utf8PathBuf};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE};

use super::AssociationStatus;

const PROTOCOL_NAME: &str = "nxm";
const PROTOCOL_DESCRIPTION: &str = "URL:Nexus Mods Protocol";
const CLASSES_PATH: &str = r"Software\Classes";
const URL_ASSOCIATIONS_SUBKEY: &str = "UrlAssociations";
const REGISTERED_APPLICATIONS_PATH: &str = r"Software\RegisteredApplications";
const USER_CHOICE_PATH: &str =
    r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\nxm\UserChoice";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssociationState {
    pub status: AssociationStatus,
    pub registered: bool,
    pub has_registration_entries: bool,
    pub user_choice_prog_id: Option<String>,
    pub user_choice_command: Option<String>,
    pub handler_name: String,
}

pub struct NxmRegistrationOptions {
    pub application_name: String,
    pub application_description: String,
    pub executable_path: Utf8PathBuf,
}

impl NxmRegistrationOptions {
    pub fn prog_id(&self) -> String {
        format!("{}.nxm", self.application_name)
    }

    pub fn software_path(&self) -> String {
        format!(r"Software\{}", self.application_name)
    }

    pub fn capabilities_path(&self) -> String {
        format!(r"{}\Capabilities", self.software_path())
    }

    pub fn command(&self) -> String {
        format!("\"{}\" download --nxm \"%1\"", self.executable_path)
    }

    pub fn icon(&self) -> String {
        format!("\"{}\",0", self.executable_path)
    }
}

pub struct NxmRegistration {
    options: NxmRegistrationOptions,
}

impl NxmRegistration {
    pub fn new() -> io::Result<NxmRegistration> {
        let exe_path =
            env::current_exe().and_then(|p| Utf8PathBuf::try_from(p).map_err(io::Error::other))?;
        Ok(NxmRegistration::with_options(NxmRegistrationOptions {
            application_name: "Ariadne".into(),
            application_description: "Linux and Windows mod manager for various PC games.".into(),
            executable_path: exe_path,
        }))
    }

    pub fn with_options(options: NxmRegistrationOptions) -> Self {
        Self { options }
    }

    pub fn register(&self) -> io::Result<()> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);

        for key_name in [self.options.prog_id(), PROTOCOL_NAME.to_string()] {
            let (key, _) = hkcu.create_subkey(format!(r"{CLASSES_PATH}\{key_name}"))?;
            key.set_value("", &PROTOCOL_DESCRIPTION)?;
            key.set_value("URL Protocol", &"")?;
            let (icon, _) = key.create_subkey("DefaultIcon")?;
            icon.set_value("", &self.options.icon())?;
            let (command, _) = key.create_subkey(r"shell\open\command")?;
            command.set_value("", &self.options.command())?;
        }

        let (capabilities, _) = hkcu.create_subkey(self.options.capabilities_path())?;
        capabilities.set_value("ApplicationName", &self.options.application_name)?;
        capabilities.set_value(
            "ApplicationDescription",
            &self.options.application_description,
        )?;
        capabilities.set_value("ApplicationIcon", &self.options.icon())?;
        let (url_associations, _) = capabilities.create_subkey(URL_ASSOCIATIONS_SUBKEY)?;
        url_associations.set_value(PROTOCOL_NAME, &self.options.prog_id())?;

        let (registered_applications, _) = hkcu.create_subkey(REGISTERED_APPLICATIONS_PATH)?;
        registered_applications.set_value(
            &self.options.application_name,
            &self.options.capabilities_path(),
        )?;

        Ok(())
    }

    pub fn unregister(&self) -> io::Result<()> {
        let expected_command = self.options.command();

        if let Some(prog_id) = user_choice_prog_id()
            && self.is_own_handler(&prog_id, &expected_command)
        {
            let _ = delete_user_subkey_tree(USER_CHOICE_PATH);
        }

        delete_user_subkey_tree(&format!(r"{CLASSES_PATH}\{}", self.options.prog_id()))?;

        if command_matches(user_command_for_prog_id(PROTOCOL_NAME), &expected_command) {
            delete_user_subkey_tree(&format!(r"{CLASSES_PATH}\{PROTOCOL_NAME}"))?;
        }

        self.remove_capabilities()?;
        Ok(())
    }

    pub fn state(&self) -> AssociationState {
        let expected_command = self.options.command();
        let has_prog_id_key = command_matches(
            command_for_prog_id(&self.options.prog_id()),
            &expected_command,
        );
        let has_protocol_key =
            command_matches(command_for_prog_id(PROTOCOL_NAME), &expected_command);
        let registered = has_prog_id_key && has_protocol_key && self.has_capabilities();

        let status = if registered {
            AssociationStatus::Registered
        } else if has_prog_id_key || has_protocol_key {
            AssociationStatus::Incomplete
        } else {
            AssociationStatus::Unregistered
        };

        let has_registration_entries = self.has_registration_entries(&expected_command);
        let base = |status: AssociationStatus, handler_name: String| AssociationState {
            status,
            registered,
            has_registration_entries,
            user_choice_prog_id: None,
            user_choice_command: None,
            handler_name,
        };

        let Some(prog_id) = user_choice_prog_id() else {
            return base(status, self.options.application_name.clone());
        };
        if prog_id.eq_ignore_ascii_case(PROTOCOL_NAME) {
            return base(status, self.options.application_name.clone());
        }

        let command = command_for_prog_id(&prog_id);
        if prog_id.eq_ignore_ascii_case(&self.options.prog_id())
            || command_matches(command.clone(), &expected_command)
        {
            return AssociationState {
                user_choice_prog_id: Some(prog_id),
                user_choice_command: command,
                ..base(status, self.options.application_name.clone())
            };
        }

        AssociationState {
            user_choice_prog_id: Some(prog_id.clone()),
            user_choice_command: command.clone(),
            ..base(
                AssociationStatus::Overridden,
                display_name(&prog_id, command.as_deref()),
            )
        }
    }

    pub fn diagnostic_report(&self) -> String {
        let state = self.state();
        format!(
            "-- NXM Protocol --\nStatus: {:?}\nExpected Command: {}\nUserChoice ProgId: {}\nUserChoice Command: {}\nProgId Command: {}\nProtocol Key Command: {}\nMachine Protocol Key Command: {}\nCapabilities Registered: {}\nRegistration Entries Present: {}\nResolved Handler: {}",
            state.status,
            self.options.command(),
            loggable(state.user_choice_prog_id.as_deref()),
            loggable(state.user_choice_command.as_deref()),
            loggable(command_for_prog_id(&self.options.prog_id()).as_deref()),
            loggable(command_for_prog_id(PROTOCOL_NAME).as_deref()),
            loggable(machine_command_for_prog_id(PROTOCOL_NAME).as_deref()),
            self.has_capabilities(),
            state.has_registration_entries,
            state.handler_name,
        )
    }

    fn has_capabilities(&self) -> bool {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let url_association_matches = hkcu
            .open_subkey(format!(
                r"{}\{URL_ASSOCIATIONS_SUBKEY}",
                self.options.capabilities_path()
            ))
            .and_then(|key| key.get_value::<String, _>(PROTOCOL_NAME))
            .map(|value| value.eq_ignore_ascii_case(&self.options.prog_id()))
            .unwrap_or(false);
        if !url_association_matches {
            return false;
        }
        hkcu.open_subkey(REGISTERED_APPLICATIONS_PATH)
            .and_then(|key| key.get_value::<String, _>(&self.options.application_name))
            .map(|value| value.eq_ignore_ascii_case(&self.options.capabilities_path()))
            .unwrap_or(false)
    }

    fn has_registration_entries(&self, expected_command: &str) -> bool {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if user_subkey_exists(&format!(r"{CLASSES_PATH}\{}", self.options.prog_id()))
            || user_subkey_exists(&self.options.capabilities_path())
        {
            return true;
        }
        if command_matches(user_command_for_prog_id(PROTOCOL_NAME), expected_command) {
            return true;
        }
        if let Some(prog_id) = user_choice_prog_id()
            && self.is_own_handler(&prog_id, expected_command)
        {
            return true;
        }
        hkcu.open_subkey(REGISTERED_APPLICATIONS_PATH)
            .and_then(|key| key.get_value::<String, _>(&self.options.application_name))
            .map(|value| value.eq_ignore_ascii_case(&self.options.capabilities_path()))
            .unwrap_or(false)
    }

    fn is_own_handler(&self, prog_id: &str, expected_command: &str) -> bool {
        prog_id.eq_ignore_ascii_case(&self.options.prog_id())
            || command_matches(user_command_for_prog_id(prog_id), expected_command)
    }

    fn remove_capabilities(&self) -> io::Result<()> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let url_associations_path = format!(
            r"{}\{URL_ASSOCIATIONS_SUBKEY}",
            self.options.capabilities_path()
        );

        if let Ok(key) = hkcu.open_subkey_with_flags(&url_associations_path, KEY_SET_VALUE) {
            let _ = key.delete_value(PROTOCOL_NAME);
        }

        if !user_subkey_is_empty(&url_associations_path) {
            return Ok(());
        }

        delete_user_subkey_tree(&self.options.capabilities_path())?;

        if let Ok(key) = hkcu.open_subkey_with_flags(
            REGISTERED_APPLICATIONS_PATH,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
        ) && key
            .get_value::<String, _>(&self.options.application_name)
            .map(|value| value.eq_ignore_ascii_case(&self.options.capabilities_path()))
            .unwrap_or(false)
        {
            key.delete_value(&self.options.application_name)?;
        }

        if user_subkey_is_empty(&self.options.software_path()) {
            let _ = delete_user_subkey_tree(&self.options.software_path());
        }

        Ok(())
    }
}

fn user_choice_prog_id() -> Option<String> {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(USER_CHOICE_PATH)
        .ok()?
        .get_value("ProgId")
        .ok()
}

fn command_for_prog_id(prog_id: &str) -> Option<String> {
    user_command_for_prog_id(prog_id).or_else(|| machine_command_for_prog_id(prog_id))
}

fn user_command_for_prog_id(prog_id: &str) -> Option<String> {
    command_for_prog_id_at(&RegKey::predef(HKEY_CURRENT_USER), prog_id)
}

fn machine_command_for_prog_id(prog_id: &str) -> Option<String> {
    command_for_prog_id_at(&RegKey::predef(HKEY_LOCAL_MACHINE), prog_id)
}

fn command_for_prog_id_at(root: &RegKey, prog_id: &str) -> Option<String> {
    root.open_subkey(format!(r"{CLASSES_PATH}\{prog_id}\shell\open\command"))
        .ok()?
        .get_value("")
        .ok()
}

fn command_matches(command: Option<String>, expected_command: &str) -> bool {
    command
        .map(|command| command.eq_ignore_ascii_case(expected_command))
        .unwrap_or(false)
}

fn user_subkey_exists(path: &str) -> bool {
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(path).is_ok()
}

fn user_subkey_is_empty(path: &str) -> bool {
    match RegKey::predef(HKEY_CURRENT_USER).open_subkey(path) {
        Ok(key) => key.enum_keys().next().is_none() && key.enum_values().next().is_none(),
        Err(_) => true,
    }
}

fn delete_user_subkey_tree(path: &str) -> io::Result<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.open_subkey(path) {
        Ok(_) => hkcu.delete_subkey_all(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn loggable(value: Option<&str>) -> &str {
    value.unwrap_or("(none)")
}

fn display_name(prog_id: &str, command: Option<&str>) -> String {
    if let Some(command) = command {
        let executable = command.trim();
        let executable = match executable.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or(quoted),
            None => executable.split(' ').next().unwrap_or(executable),
        };
        if let Some(name) = Utf8Path::new(executable)
            .file_stem()
            .filter(|name| !name.is_empty())
        {
            return name.to_string();
        }
    }
    prog_id.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const PROTOCOL_KEY_PATH: &str = r"Software\Classes\nxm";
    const CAPTURED: [(Option<&str>, &str); 4] = [
        (None, ""),
        (None, "URL Protocol"),
        (Some("DefaultIcon"), ""),
        (Some(r"shell\open\command"), ""),
    ];

    static REGISTRY_LOCK: Mutex<()> = Mutex::new(());

    fn options() -> NxmRegistrationOptions {
        NxmRegistrationOptions {
            application_name: format!("AriadneNxmTests-{}", uuid::Uuid::new_v4().simple()),
            application_description: "Round-trip test entry".into(),
            executable_path: Utf8PathBuf::from(r"C:\Windows\notepad.exe"),
        }
    }

    struct ProtocolKeySnapshot {
        existed: bool,
        values: [Option<String>; 4],
    }

    impl ProtocolKeySnapshot {
        fn capture() -> Self {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let existed = hkcu.open_subkey(PROTOCOL_KEY_PATH).is_ok();
            let values = CAPTURED.map(|(subkey, name)| {
                let path = match subkey {
                    Some(subkey) => format!(r"{PROTOCOL_KEY_PATH}\{subkey}"),
                    None => PROTOCOL_KEY_PATH.to_string(),
                };
                hkcu.open_subkey(path)
                    .ok()
                    .and_then(|key| key.get_value(name).ok())
            });
            Self { existed, values }
        }
    }

    impl Drop for ProtocolKeySnapshot {
        fn drop(&mut self) {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            if !self.existed {
                let _ = hkcu.delete_subkey_all(PROTOCOL_KEY_PATH);
                return;
            }
            for ((subkey, name), value) in CAPTURED.iter().zip(self.values.iter()) {
                let path = match subkey {
                    Some(subkey) => format!(r"{PROTOCOL_KEY_PATH}\{subkey}"),
                    None => PROTOCOL_KEY_PATH.to_string(),
                };
                let Ok((key, _)) = hkcu.create_subkey(path) else {
                    continue;
                };
                match value {
                    Some(value) => key.set_value(name, value).unwrap(),
                    None => {
                        let _ = key.delete_value(name);
                    }
                }
            }
        }
    }

    #[test]
    fn register_then_unregister_round_trips() {
        let _lock = REGISTRY_LOCK.lock().unwrap();
        let _snapshot = ProtocolKeySnapshot::capture();
        let registration = NxmRegistration::with_options(options());

        let initial = registration.state();
        assert!(!initial.registered);
        assert!(!initial.has_registration_entries);

        registration.register().unwrap();
        registration.register().unwrap();

        let registered = registration.state();
        assert!(registered.registered);
        assert!(registered.has_registration_entries);
        assert_eq!(registered.status, AssociationStatus::Registered);

        registration.unregister().unwrap();

        let cleaned = registration.state();
        assert!(!cleaned.registered);
        assert!(!cleaned.has_registration_entries);
    }

    #[test]
    fn unregister_without_registration_succeeds() {
        let _lock = REGISTRY_LOCK.lock().unwrap();
        let registration = NxmRegistration::with_options(options());

        registration.unregister().unwrap();

        let state = registration.state();
        assert!(!state.registered);
        assert!(!state.has_registration_entries);
    }

    #[test]
    fn diagnostic_report_contains_status_and_expected_command() {
        let _lock = REGISTRY_LOCK.lock().unwrap();
        let registration = NxmRegistration::with_options(options());

        let report = registration.diagnostic_report();

        assert!(report.contains("-- NXM Protocol --"));
        assert!(report.contains("Status:"));
        assert!(report.contains(&registration.options.command()));
    }
}
