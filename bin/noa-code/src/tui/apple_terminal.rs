use std::process::{Command, Stdio};
use std::time::Duration;

use super::terminal_command_output;

const MANUAL: &str =
    "In Terminal Settings → Profiles → Keyboard, enable “Use Option as Meta key” for your profile.";

// https://developer.apple.com/documentation/scriptingbridge/sbapplication/sendmode
// https://docs.rs/objc2-core-services/latest/objc2_core_services/constant.kAEDoNotPromptForUserConsent.html
// https://developer.apple.com/documentation/corefoundation/preferences-utilities
const PROFILE: &str = r#"
ObjC.import('Foundation');
ObjC.import('ScriptingBridge');

function tabForTty(windows, tty) {
    for (let windowIndex = 0; windowIndex < windows.count; windowIndex++) {
        const tabs = windows.objectAtIndex(windowIndex).tabs;
        for (let tabIndex = 0; tabIndex < tabs.count; tabIndex++) {
            const tab = tabs.objectAtIndex(tabIndex);
            if (ObjC.unwrap(tab.tty) === tty) return tab;
        }
    }
}

function run(argv = []) {
    const domain = 'com.apple.Terminal';
    const terminal = $.SBApplication.applicationWithBundleIdentifier(domain);
    if (!terminal.isRunning) return;
    const waitForReply = 0x00000003;
    const neverInteract = 0x00000010;
    const doNotPromptForConsent = 0x00020000;
    terminal.setSendMode(waitForReply | neverInteract | doNotPromptForConsent);
    terminal.setTimeout(12);

    const tty = argv[0];
    const tab = tty
        ? tabForTty(terminal.windows, tty)
        : terminal.windows.objectAtIndex(0).selectedTab;
    if (!tab) return;
    const name = tab.currentSettings.name;
    const key = 'Window Settings';
    const defaults = $.NSUserDefaults.standardUserDefaults;
    const profiles = defaults.persistentDomainForName(domain).objectForKey(key);
    const profile = profiles.objectForKey(name);
    if (profile.isNil()) return;
    const silent = ObjC.unwrap(profile.objectForKey('Bell')) === false;
    if (!tty) return silent ? 'silent' : undefined;

    ObjC.import('AppKit');
    ObjC.import('CoreFoundation');
    const muteBell = argv[1] === 'mute' && $.NSWorkspace.sharedWorkspace.isVoiceOverEnabled === false;
    const meta = 'useOptionAsMetaKey';
    const result = muteBell ? 'silent' : 'keep-bell';
    if (ObjC.unwrap(profile.objectForKey(meta)) === true && (!muteBell || silent)) {
        return 'configured-' + result;
    }
    if (defaults.objectIsForcedForKeyInDomain(key, domain)) return;
    const updatedProfile = profile.mutableCopy;
    updatedProfile.setObjectForKey($.NSNumber.numberWithBool(true), meta);
    if (muteBell) updatedProfile.setObjectForKey($.NSNumber.numberWithBool(false), 'Bell');
    const updated = profiles.mutableCopy;
    updated.setObjectForKey(updatedProfile, name);
    $.CFPreferencesSetAppValue($(key), updated, $(domain));
    if (!$.CFPreferencesAppSynchronize($(domain))) return;
    const saved = $.CFPreferencesCopyAppValue($(key), $(domain)).objectForKey(name);
    if (ObjC.unwrap(saved.objectForKey(meta)) === true &&
        (!muteBell || ObjC.unwrap(saved.objectForKey('Bell')) === false)) {
        return 'updated-' + result;
    }
}
"#;

pub(super) fn silent_bell(osascript: &mut Command) -> bool {
    script(osascript, &[], Duration::from_millis(500)).as_deref() == Some(b"silent\n")
}

#[cfg(target_os = "macos")]
pub(super) fn report(manual: bool) -> String {
    if manual {
        return MANUAL.to_owned();
    }
    let version = terminal_command_output(
        Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .stdin(Stdio::null()),
        Duration::from_millis(500),
    );
    if !version.as_deref().is_some_and(supported_version) {
        return format!("Automatic Apple Terminal setup is available through macOS 26.\n{MANUAL}");
    }
    let tty = terminal_command_output(
        Command::new("/usr/bin/tty").stdin(Stdio::inherit()),
        Duration::from_millis(500),
    );
    let tty = tty.as_deref().and_then(|tty| std::str::from_utf8(tty).ok());
    let screen_reader = super::screen_reader::preserve_terminal_bell();
    let lock = std::env::home_dir()
        .map(|home| home.join("Library/Preferences/.noa-code-terminal.lock"))
        .and_then(|lock| crate::settings::lock_personal_file(&lock).ok());
    if lock.is_none() {
        return format!("Could not open Apple Terminal preferences.\n{MANUAL}");
    }
    configure(&mut Command::new("/usr/bin/osascript"), tty, screen_reader)
}

fn supported_version(version: &[u8]) -> bool {
    std::str::from_utf8(version)
        .ok()
        .and_then(|version| version.trim().split('.').next()?.parse::<u32>().ok())
        .is_some_and(|major| (10..=26).contains(&major))
}

fn configure(osascript: &mut Command, tty: Option<&str>, screen_reader: bool) -> String {
    let Some(tty) = tty.map(str::trim).filter(|tty| tty.starts_with("/dev/tty")) else {
        return format!("Could not identify the active Terminal profile.\n{MANUAL}");
    };
    let bell = if screen_reader { "keep" } else { "mute" };
    match script(osascript, &[tty, bell], Duration::from_secs(2)).as_deref() {
        Some(b"updated-silent\n") => "Enabled Option as Meta and disabled the audible bell for your Apple Terminal profile. Restart Terminal to apply the settings.".to_owned(),
        Some(b"updated-keep-bell\n") => "Enabled Option as Meta for your Apple Terminal profile. Restart Terminal to apply the setting.".to_owned(),
        Some(b"configured-silent\n" | b"configured-keep-bell\n") => {
            "Apple Terminal profile is already configured.".to_owned()
        }
        _ => format!("Could not update the active Terminal profile.\n{MANUAL}"),
    }
}

fn script(osascript: &mut Command, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    terminal_command_output(
        osascript
            .args(["-l", "JavaScript", "-e", PROFILE])
            .args(args)
            .stdin(Stdio::null()),
        timeout,
    )
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn terminal_profile_must_confirm_silent_bell_before_notifying() {
        let work = noa_code_tools::tempdir().unwrap();
        let program = work.path().join("osascript");
        assert!(!silent_bell(Command::new("/bin/sh").arg(&program)));

        for (body, disabled) in [
            ("printf 'silent\\n'", true),
            ("printf 'audible\\n'", false),
            ("printf 'silent\\n'; exit 1", false),
            ("exit 0", false),
        ] {
            noa_code_tools::subprocess::write_executable(
                &program,
                format!("#!/bin/sh\n[ \"$#\" -eq 4 ] && [ \"$1 $2 $3\" = '-l JavaScript -e' ] || exit 1\n{body}\n"),
            )
            .unwrap();
            assert_eq!(
                silent_bell(Command::new("/bin/sh").arg(&program)),
                disabled,
                "{body}"
            );
        }
    }

    #[test]
    fn an_unresponsive_terminal_profile_does_not_delay_notifications_indefinitely() {
        let work = noa_code_tools::tempdir().unwrap();
        let program = work.path().join("osascript");
        noa_code_tools::subprocess::write_executable(&program, "#!/bin/sh\nexec /bin/sleep 5\n")
            .unwrap();
        let started = Instant::now();
        assert!(!silent_bell(Command::new("/bin/sh").arg(&program)));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn terminal_profile_setup_is_limited_to_supported_macos_versions() {
        assert!(supported_version(b"10.15.7\n"));
        assert!(supported_version(b"26.1\n"));
        assert!(!supported_version(b"27.0.1\n"));
        assert!(!supported_version(b""));
        assert!(!supported_version(b"unknown\n"));
    }

    #[test]
    fn terminal_profile_setup_uses_the_session_tty_and_respects_screen_reader_mode() {
        let work = noa_code_tools::tempdir().unwrap();
        let program = work.path().join("osascript");
        noa_code_tools::subprocess::write_executable(
            &program,
            "#!/bin/sh\n[ \"$#\" -eq 6 ] && [ \"$1 $2 $3 $5\" = '-l JavaScript -e /dev/ttys004' ] || exit 1\ncase \"$6\" in\n  keep) printf 'updated-keep-bell\\n' ;;\n  mute) printf 'updated-silent\\n' ;;\n  *) exit 1 ;;\nesac\n",
        )
        .unwrap();
        let tty = Some("/dev/ttys004\n");
        let setup = |tty, reader| configure(Command::new("/bin/sh").arg(&program), tty, reader);
        assert!(setup(tty, false).contains("disabled the audible bell"));
        assert_eq!(
            setup(tty, true),
            "Enabled Option as Meta for your Apple Terminal profile. Restart Terminal to apply the setting."
        );
        assert!(setup(Some("/dev/ttys009"), false).contains(MANUAL));
        assert!(setup(None, false).contains(MANUAL));
    }
}
