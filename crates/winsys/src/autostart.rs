//! Starting the (elevated) GUI at logon without a UAC prompt, through a scheduled task named `GooseSplit`.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameSamCompatible};
use windows::core::PWSTR;

use crate::util::system32_dir;

/// The scheduled task's name (in the root folder of the task library).
const TASK_NAME: &str = "GooseSplit";
/// Process creation flag: no console window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// File share mode: others may read, but not write, rename or delete.
const FILE_SHARE_READ: u32 = 0x1;

/// Whether the logon task exists.
pub fn is_enabled() -> bool {
    schtasks().args(["/Query", "/TN", TASK_NAME]).output().is_ok_and(|output| output.status.success())
}

/// Whether `exe` lies under Program Files, where only administrators can change it.
///
/// The logon task starts the program with administrator rights and without asking. From a folder
/// any program can write to (a portable copy on the desktop, say), that would hand those rights to
/// whatever replaced the file.
pub fn is_protected(exe: &Path) -> bool {
    crate::update::program_files().is_some_and(|folder| is_under(exe, &folder))
}

fn is_under(file: &Path, folder: &Path) -> bool {
    let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    let (file, folder) = (lower(file), lower(folder));
    // `..` could lead out of the folder again.
    file.starts_with(folder) && !file.components().any(|part| part == std::path::Component::ParentDir)
}

/// Registers (or replaces) the logon task: at logon of the current user, run `exe` with `args`, elevated as far as the
/// user's account allows, without a UAC prompt. Needs an elevated process; on failure returns what `schtasks` reported.
/// Refuses a program that is not protected (see [`is_protected`]).
pub fn enable(exe: &Path, args: &str) -> Result<(), String> {
    if !is_protected(exe) {
        return Err("this copy is not in Program Files, so any program could replace it and be started with administrator rights. Install GooseSplit with its installer to start it with Windows.".to_owned());
    }
    let user = current_user().ok_or("cannot determine the current user name")?;
    let folder = exe.parent().map(crate::update::updates_folder).ok_or("the program has no folder")?;
    std::fs::create_dir_all(&folder).map_err(|e| format!("cannot make the folder {}: {e}", folder.display()))?;
    let definition = TaskFile::create(&folder, &task_xml(&user, &exe.to_string_lossy(), args))?;
    let output = schtasks()
        .args(["/Create", "/TN", TASK_NAME, "/XML"])
        .arg(&definition.path)
        .arg("/F")
        .output()
        .map_err(|e| format!("cannot run schtasks.exe: {e}"))?;
    if output.status.success() { Ok(()) } else { Err(failure_text(&output)) }
}

/// Removes the logon task. Succeeds if the task did not exist.
pub fn disable() -> Result<(), String> {
    let output = schtasks().args(["/Delete", "/TN", TASK_NAME, "/F"]).output().map_err(|e| format!("cannot run schtasks.exe: {e}"))?;
    if output.status.success() || !is_enabled() { Ok(()) } else { Err(failure_text(&output)) }
}

/// `schtasks.exe` from the system directory, set up to run without a console window.
fn schtasks() -> Command {
    let mut command = Command::new(system32_dir().join("schtasks.exe"));
    command.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
    command
}

/// What the tool said when it failed: its error output, else its normal output, else the exit code.
fn failure_text(output: &Output) -> String {
    let text = [&output.stderr, &output.stdout].into_iter().map(|bytes| decode_oem(bytes).trim().to_owned()).find(|text| !text.is_empty());
    text.unwrap_or_else(|| format!("schtasks.exe failed ({})", output.status))
}

/// Decodes console output, which is in the system's OEM code page.
fn decode_oem(bytes: &[u8]) -> String {
    // More than enough for an error message, and keeps the lengths far inside what the API takes.
    let bytes = bytes.get(..bytes.len().min(64 * 1024)).unwrap_or_default();
    if bytes.is_empty() {
        return String::new();
    }
    // SAFETY: the input slice is valid for its length; without an output buffer the call only measures.
    let needed = unsafe { MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None) }.max(0) as usize;
    let mut text = vec![0u16; needed];
    // SAFETY: both slices are valid for their lengths, which the wrapper passes along.
    let written = unsafe { MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut text)) }.max(0) as usize;
    match text.get(..written) {
        Some(text) if written > 0 => String::from_utf16_lossy(text),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The current user as `DOMAIN\user` (for a local account the domain is the computer name).
fn current_user() -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut len = buffer.len() as u32;
    // SAFETY: the buffer is valid for `len` UTF-16 units and `len` is a valid in/out pointer.
    let found = unsafe { GetUserNameExW(NameSamCompatible, Some(PWSTR(buffer.as_mut_ptr())), &mut len) };
    let name = String::from_utf16_lossy(buffer.get(..len as usize)?);
    (found != 0 && !name.is_empty()).then_some(name)
}

/// The task definition file, deleted when dropped.
///
/// `schtasks` opens the file again by its path, so the whole path must be out of reach of programs that are not elevated:
/// in the user's temporary directory one of them could redirect a folder of the path (a junction) and have a task of its
/// own registered with administrator rights. [`enable`] therefore puts the file in the installation's `updates` folder,
/// where only administrators can write; what a crash leaves there goes at the next start or with the uninstallation. After
/// writing, the file is also reopened in a way that denies writing, renaming and deleting while `schtasks` reads it, and
/// its content is checked.
struct TaskFile {
    path: PathBuf,
    lock: Option<File>,
}

impl TaskFile {
    fn create(folder: &Path, xml: &str) -> Result<Self, String> {
        // UTF-16 LE with a byte order mark, as the XML declaration says.
        let bytes: Vec<u8> = std::iter::once(0xFEFFu16).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_nanos()).unwrap_or_default();
        let path = folder.join(format!("goosesplit-task-{}-{stamp}.xml", std::process::id()));
        let describe = |e: std::io::Error| format!("cannot write the task definition to {}: {e}", path.display());

        let mut created = OpenOptions::new().write(true).create_new(true).open(&path).map_err(describe)?;
        // From here on the file is ours to remove, also when a later step fails.
        let mut file = Self { path: path.clone(), lock: None };
        created.write_all(&bytes).map_err(describe)?;
        drop(created);

        let mut lock = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path).map_err(describe)?;
        let mut on_disk = Vec::with_capacity(bytes.len());
        lock.read_to_end(&mut on_disk).map_err(describe)?;
        if on_disk != bytes {
            return Err(format!("the task definition {} was changed by another program", path.display()));
        }
        file.lock = Some(lock);
        Ok(file)
    }
}

impl Drop for TaskFile {
    fn drop(&mut self) {
        // Close our handle first: it denies deletion.
        self.lock = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The task definition: start `exe` with `args` when `user` logs on, with the highest privileges the account has.
fn task_xml(user: &str, exe: &str, args: &str) -> String {
    let user = xml_escape(user);
    let arguments = if args.trim().is_empty() { String::new() } else { format!("\n      <Arguments>{}</Arguments>", xml_escape(args)) };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Starts GooseSplit when {user} logs on.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>{arguments}
    </Exec>
  </Actions>
</Task>
"#,
        command = xml_escape(exe),
    )
}

/// Escapes text for use as XML element content or attribute value; characters XML 1.0 cannot carry are dropped.
fn xml_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\n' | '\r' => escaped.push(c),
            c if c < ' ' || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_markup_and_drops_control_characters() {
        assert_eq!(xml_escape(r#"a<b>&"c'"#), "a&lt;b&gt;&amp;&quot;c&apos;");
        assert_eq!(xml_escape("a\u{1}b\tc"), "ab\tc");
    }

    #[test]
    fn task_definition_holds_the_escaped_values() {
        let xml = task_xml(r"PC\Tom & Co", r"C:\Program Files\R&D <x>\goosesplit.exe", r#"--minimized --name "a<b""#);
        assert!(xml.starts_with(r#"<?xml version="1.0" encoding="UTF-16"?>"#));
        assert_eq!(xml.matches(r"<UserId>PC\Tom &amp; Co</UserId>").count(), 2, "trigger and principal");
        assert!(xml.contains(r"<Command>C:\Program Files\R&amp;D &lt;x&gt;\goosesplit.exe</Command>"));
        assert!(xml.contains("<Arguments>--minimized --name &quot;a&lt;b&quot;</Arguments>"));
        for setting in [
            "<LogonType>InteractiveToken</LogonType>",
            "<RunLevel>HighestAvailable</RunLevel>",
            "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
            "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
            "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "<AllowStartOnDemand>true</AllowStartOnDemand>",
            "<Enabled>true</Enabled>",
        ] {
            assert!(xml.contains(setting), "missing {setting}");
        }
        // Nothing unescaped from the inputs can open or close an element.
        assert!(!xml.contains("<x>") && !xml.contains("a<b"));
    }

    #[test]
    fn task_definition_omits_empty_arguments() {
        assert!(!task_xml(r"PC\user", r"C:\goosesplit.exe", "  ").contains("<Arguments>"));
    }

    #[test]
    fn task_file_is_utf16_with_bom_and_removed_afterwards() {
        let file = TaskFile::create(&std::env::temp_dir(), "<Task>ä</Task>").expect("temp file");
        let path = file.path.clone();
        let bytes = std::fs::read(&path).expect("readable while held");
        assert_eq!(bytes.get(..4), Some(&[0xFF, 0xFE, b'<', 0][..]));
        assert_eq!(bytes.len(), 2 + 2 * "<Task>ä</Task>".encode_utf16().count());
        // While the definition is held nobody can replace it.
        assert!(std::fs::write(&path, b"other").is_err());
        assert!(std::fs::remove_file(&path).is_err());
        drop(file);
        assert!(!path.exists());
    }

    /// Lets the Task Scheduler parse the definition into an in-memory task, which checks it against the schema, and
    /// reads the values back. Nothing is registered: `NewTask` only creates an empty definition object.
    #[test]
    #[ignore = "talks to the live system"]
    fn task_scheduler_accepts_the_definition() {
        let user = current_user().expect("user name");
        let exe = r"C:\Program Files\Goose & Split\goosesplit <test>.exe";
        let args = r#"--minimized --profile "a&b <c>""#;
        for args in [args, ""] {
            let file = TaskFile::create(&std::env::temp_dir(), &task_xml(&user, exe, args)).expect("temp file");
            // Single quotes only, so that the script survives the command line unchanged.
            let script = concat!(
                "$s = New-Object -ComObject Schedule.Service; $s.Connect(); $t = $s.NewTask(0); ",
                "$t.XmlText = [IO.File]::ReadAllText($env:GOOSESPLIT_TASK_XML); ",
                "$a = $t.Actions.Item(1); $l = $t.Triggers.Item(1); $p = $t.Principal; $c = $t.Settings; ",
                "'path=' + $a.Path; 'args=' + $a.Arguments; 'user=' + $p.UserId; 'trigger=' + $l.Type + ' ' + $l.UserId; ",
                "'runlevel=' + $p.RunLevel + ' logon=' + $p.LogonType; ",
                "'settings=' + (($c.MultipleInstances, $c.DisallowStartIfOnBatteries, $c.StopIfGoingOnBatteries, ",
                "$c.ExecutionTimeLimit, $c.AllowDemandStart, $c.Enabled, $c.Priority) -join ' ')",
            );
            let output = Command::new(system32_dir().join(r"WindowsPowerShell\v1.0\powershell.exe"))
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .env("GOOSESPLIT_TASK_XML", &file.path)
                .output()
                .expect("powershell runs");
            let (stdout, stderr) = (decode_oem(&output.stdout), decode_oem(&output.stderr));
            println!("{stdout}{stderr}");
            assert!(output.status.success() && stderr.trim().is_empty(), "the Task Scheduler rejected the definition");
            let lines: Vec<&str> = stdout.lines().map(str::trim).collect();
            assert!(lines.contains(&format!("path={exe}").as_str()));
            assert!(lines.contains(&format!("args={args}").as_str()));
            assert!(lines.contains(&format!("user={user}").as_str()));
            // TASK_TRIGGER_LOGON = 9; TASK_RUNLEVEL_HIGHEST = 1, TASK_LOGON_INTERACTIVE_TOKEN = 3; TASK_INSTANCES_IGNORE_NEW = 2.
            assert!(lines.contains(&format!("trigger=9 {user}").as_str()));
            assert!(lines.contains(&"runlevel=1 logon=3"));
            assert!(lines.contains(&"settings=2 False False PT0S True True 4"));
        }
    }

    #[test]
    fn only_a_program_under_program_files_is_protected() {
        let folder = Path::new(r"C:\Program Files");
        assert!(is_under(Path::new(r"c:\program files\GooseSplit\goosesplit.exe"), folder));
        for outside in [r"C:\Program Files Fake\goosesplit.exe", r"D:\Program Files\goosesplit.exe", r"C:\Program Files\..\Users\x\goosesplit.exe"] {
            assert!(!is_under(Path::new(outside), folder), "{outside}");
        }
    }

    #[test]
    fn oem_text_is_decoded() {
        assert_eq!(decode_oem(b"ERROR: Access is denied.\r\n").trim(), "ERROR: Access is denied.");
        assert_eq!(decode_oem(b""), "");
    }

    #[test]
    fn current_user_has_a_domain_part() {
        let user = current_user().expect("user name");
        assert!(user.contains('\\'), "{user}");
    }
}
