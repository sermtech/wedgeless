//! FlexASIO's settings file (CORE-API 11, 2026-11-27 wave 2; ROUTING 1). FlexASIO reads `%USERPROFILE%\FlexASIO.toml`
//! when the driver opens, so the exclusive-mode setting reaches the driver only through this file: written before the
//! device is opened, never after. Every other line and comment of the file is kept as the engineer left it.

use crate::persist::write_atomic;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use wl_core::types::Device;

/// The settings FlexASIO writes into its file (and the one backend it may use: the WASAPI one it toggles).
const BACKEND: &str = "backend = \"Windows WASAPI\"";
const EXCLUSIVE_KEY: &str = "wasapiExclusiveMode";

/// The file FlexASIO reads when the driver opens: `%USERPROFILE%\FlexASIO.toml` (`HOME` on macOS and Linux).
pub fn settings_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join("FlexASIO.toml"))
}

/// The value `device.select` has to write for `device`, if any: only FlexASIO takes one, and only a value that differs
/// from the one in force is a change. `None` (the driver's own file decides) writes nothing: there is no line for "let
/// the file decide".
pub fn exclusive_change(device: &Device, in_force: Option<bool>) -> Option<bool> {
    device.exclusive.filter(|_| device.is_flexasio() && device.exclusive != in_force)
}

/// Rewrites FlexASIO's settings file: `backend = "Windows WASAPI"` at the top level and `wasapiExclusiveMode = <bool>`
/// in `[input]` and `[output]`, every other line and comment kept. A missing file is created with just those lines; any
/// I/O error (an unwritable path, a folder, no permission) is returned, never swallowed. The file is written whole or
/// not at all (CORE-API 11, 2026-12-01).
pub fn write_settings(path: &Path, exclusive: bool) -> io::Result<()> {
    let content = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    write_atomic(path, rewrite(&content, exclusive).as_bytes())
}

/// The file exactly as it is now, byte for byte: `None` when it does not exist. Kept before a write, so a write that
/// the engine does not end up using can be undone (see `put_back`).
pub fn saved_content(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Puts the file back exactly as `saved_content` found it: its bytes, or no file at all when there was none.
pub fn put_back(path: &Path, content: Option<&[u8]>) -> io::Result<()> {
    match content {
        Some(bytes) => write_atomic(path, bytes),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        },
    }
}

/// The key of a TOML line, or the whole line when it has no `=` (a comment, a section header, a blank line).
fn key_of(line: &str) -> &str {
    line.split('=').next().unwrap_or("").trim()
}

/// The name in a TOML table header, or `None` for any other line: a comment may follow the header (CORE-API 11,
/// 2026-12-01).
fn table_of(line: &str) -> Option<&str> {
    let (name, after) = line.trim().strip_prefix('[')?.split_once(']')?;
    // The second bracket of an array of tables (`[[x]]`).
    let after = after.trim_start_matches(']').trim();
    (after.is_empty() || after.starts_with('#')).then(|| name.trim().trim_matches(['"', '\'']))
}

/// The settings text: `backend` at the top level, `wasapiExclusiveMode` in `[input]` and `[output]`, every other line
/// as it was, line ends included. A key or a section that is missing is added.
pub fn rewrite(content: &str, exclusive: bool) -> String {
    // Notepad and PowerShell 5.1 write a UTF-8 byte-order mark: it belongs at the start of the file, never in the first
    // key (a mark in the key hides that line, and the added `backend` makes the file invalid TOML).
    let (bom, body) = match content.strip_prefix('\u{FEFF}') {
        Some(rest) => ("\u{FEFF}", rest),
        None => ("", content),
    };
    // Lines keep a carriage return of their own; an added one gets it when the file has them.
    let cr = if body.contains("\r\n") { "\r" } else { "" };
    let value = if exclusive { "true" } else { "false" };
    let added = format!("{EXCLUSIVE_KEY} = {value}{cr}");
    let mut lines: Vec<String> = body.split_terminator('\n').map(str::to_string).collect();
    if let Some(last) = lines.last_mut().filter(|_| !body.ends_with('\n')) {
        last.push_str(cr);
    }
    let mut out: Vec<String> = Vec::new();
    // "" is the top level; "input" and "output" are the two sections the toggle lives in.
    let mut section = "";
    let mut has_key = false;
    // Blank lines at the end of `[input]` / `[output]` wait here, so an added key lands after the section's own keys.
    let mut blanks: Vec<String> = Vec::new();
    let mut backend_done = false;
    let mut input_seen = false;
    let mut output_seen = false;
    for line in &lines {
        let trimmed = line.trim();
        if let Some(table) = table_of(line) {
            close(&mut out, section, has_key, &added, &mut blanks);
            section = match table {
                "input" => "input",
                "output" => "output",
                _ => "other",
            };
            has_key = false;
            input_seen |= section == "input";
            output_seen |= section == "output";
            out.push(line.to_string());
            continue;
        }
        if trimmed.is_empty() && (section == "input" || section == "output") {
            blanks.push(line.to_string());
            continue;
        }
        out.append(&mut blanks);
        let own = if line.ends_with('\r') { "\r" } else { "" };
        if section == "" && key_of(trimmed) == "backend" {
            out.push(format!("{BACKEND}{own}"));
            backend_done = true;
            continue;
        }
        if (section == "input" || section == "output") && key_of(trimmed) == EXCLUSIVE_KEY {
            out.push(format!("{EXCLUSIVE_KEY} = {value}{own}"));
            has_key = true;
            continue;
        }
        out.push(line.to_string());
    }
    close(&mut out, section, has_key, &added, &mut blanks);
    if !backend_done {
        out.insert(0, format!("{BACKEND}{cr}"));
    }
    for (seen, name) in [(input_seen, "input"), (output_seen, "output")] {
        if !seen {
            out.push(format!("[{name}]{cr}"));
            out.push(added.clone());
        }
    }
    let mut text = out.join("\n");
    text.push('\n');
    format!("{bom}{text}")
}

/// Ends a section: `wasapiExclusiveMode` goes in when `[input]` or `[output]` did not have it, before the blank lines
/// that trailed it.
fn close(out: &mut Vec<String>, section: &str, has_key: bool, added: &str, blanks: &mut Vec<String>) {
    if !has_key && (section == "input" || section == "output") {
        out.push(added.to_string());
    }
    out.append(blanks);
}

#[cfg(test)]
mod tests {
    use super::*;
    use wl_core::types::Driver;

    /// A settings file as the engineer leaves it: comments, a chosen input device, a latency value.
    const HAND_EDITED: &str = "\
# FlexASIO, set up by hand for the X32
backend = \"Windows WASAPI\"
bufferSizeSamples = 128

[input]
device = \"Microphone (USB)\"
# the input follows the same toggle

[output]
suggestedLatencySeconds = 0.0
wasapiExclusiveMode = true
# keep this line too\n";

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wl-flexasio-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn exclusive_true_and_false_keep_every_other_line_and_comment() {
        let head = "\
# FlexASIO, set up by hand for the X32
backend = \"Windows WASAPI\"
bufferSizeSamples = 128

[input]
device = \"Microphone (USB)\"
# the input follows the same toggle
";
        let tail = "

[output]
suggestedLatencySeconds = 0.0
";
        let comment = "# keep this line too\n";
        assert_eq!(rewrite(HAND_EDITED, true), format!("{head}wasapiExclusiveMode = true{tail}wasapiExclusiveMode = true\n{comment}"));
        assert_eq!(rewrite(HAND_EDITED, false), format!("{head}wasapiExclusiveMode = false{tail}wasapiExclusiveMode = false\n{comment}"));
        // And a second toggle keeps them as well: the line it wrote is replaced, not added again.
        let once = rewrite(HAND_EDITED, false);
        let twice = rewrite(&once, true);
        assert_eq!(twice, rewrite(HAND_EDITED, true));
        assert_eq!(twice.matches(EXCLUSIVE_KEY).count(), 2, "one line per section: {twice}");
    }

    #[test]
    fn a_byte_order_mark_stays_first_and_its_first_key_is_matched() {
        // Notepad and PowerShell 5.1 write a UTF-8 byte-order mark: the line after it is still the `backend` key, so it
        // is replaced, never joined by a second one (two would be invalid TOML).
        let dir = temp("bom");
        let path = dir.join("FlexASIO.toml");
        fs::write(&path, "\u{FEFF}backend = \"Windows ASIO\"\nbufferSizeSamples = 64\n").unwrap();
        write_settings(&path, true).expect("the file is rewritten");
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.starts_with("\u{FEFF}backend = \"Windows WASAPI\"\n"), "the mark stays first: {after:?}");
        assert_eq!(after.matches("backend =").count(), 1, "one backend line: {after:?}");
        assert!(after.contains("bufferSizeSamples = 64"), "the other lines are kept: {after:?}");
    }

    #[test]
    fn a_header_with_a_comment_after_it_is_the_same_table() {
        // Valid TOML; a table added a second time would not be, and the driver would refuse the whole file.
        let before = "backend = \"Windows WASAPI\"\n[input] # the desk [X32]\ndevice = \"X\"\n[ output ]   # mains\nwasapiExclusiveMode = false\n";
        assert_eq!(
            rewrite(before, true),
            "backend = \"Windows WASAPI\"\n[input] # the desk [X32]\ndevice = \"X\"\nwasapiExclusiveMode = true\n[ output ]   # mains\nwasapiExclusiveMode = true\n"
        );
        // A key of another table is not [input]'s.
        let other = "[input]\n[mine] # not [output]\nwasapiExclusiveMode = false\n";
        let after = rewrite(other, true);
        assert!(after.contains("[mine] # not [output]\nwasapiExclusiveMode = false\n"), "{after}");
    }

    #[test]
    fn the_file_keeps_its_line_ends() {
        for before in [HAND_EDITED.to_string(), HAND_EDITED.trim_end().to_string(), "bufferSizeSamples = 64\n".to_string()] {
            let dos = before.replace('\n', "\r\n");
            assert_eq!(rewrite(&dos, true), rewrite(&before, true).replace('\n', "\r\n"), "{before:?}");
        }
    }

    #[test]
    fn the_file_is_written_whole_or_not_at_all() {
        // The old content is never written over in place (a crash there leaves half a file): what it was stays as it
        // was under a second name of the same file, and nothing is left beside the new one.
        let dir = temp("atomic");
        let (path, old) = (dir.join("FlexASIO.toml"), dir.join("old.toml"));
        fs::write(&path, HAND_EDITED).unwrap();
        fs::hard_link(&path, &old).unwrap();
        write_settings(&path, false).expect("the file is rewritten");
        assert_eq!(fs::read_to_string(&old).unwrap(), HAND_EDITED);
        assert_eq!(fs::read_to_string(&path).unwrap(), rewrite(HAND_EDITED, false));
        fs::remove_file(&old).unwrap();
        fs::hard_link(&path, &old).unwrap();
        put_back(&path, Some(HAND_EDITED.as_bytes())).expect("the file is put back");
        assert_eq!(fs::read_to_string(&old).unwrap(), rewrite(HAND_EDITED, false));
        assert_eq!(fs::read_to_string(&path).unwrap(), HAND_EDITED);
        let names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn a_missing_file_is_created_with_just_those_lines() {
        let dir = temp("create");
        let path = dir.join("FlexASIO.toml");
        write_settings(&path, true).expect("a missing file is created");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{BACKEND}\n[input]\n{EXCLUSIVE_KEY} = true\n[output]\n{EXCLUSIVE_KEY} = true\n")
        );
        // A file with none of the keys gets them added and keeps what it had.
        fs::write(&path, "bufferSizeSamples = 64\n").unwrap();
        write_settings(&path, false).expect("the file is rewritten");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{BACKEND}\nbufferSizeSamples = 64\n[input]\n{EXCLUSIVE_KEY} = false\n[output]\n{EXCLUSIVE_KEY} = false\n")
        );
    }

    #[test]
    fn a_path_that_cannot_be_written_returns_the_error() {
        let dir = temp("error");
        let folder = dir.join("a-folder.toml");
        fs::create_dir_all(&folder).unwrap();
        let e = write_settings(&folder, true).expect_err("a folder cannot be written");
        assert!(e.kind() != io::ErrorKind::NotFound || folder.exists(), "the error is the path's, not a guess: {e}");
        let missing_parent = dir.join("no-such-folder").join("FlexASIO.toml");
        assert!(write_settings(&missing_parent, true).is_err(), "a missing parent folder is an error too");
    }

    #[test]
    fn only_flexasio_takes_an_exclusive_change() {
        let flex = Device { driver: Driver::Asio, input_name: "FlexASIO".into(), output_name: "FlexASIO".into(), block: 128, exclusive: Some(true) };
        let wasapi = Device { driver: Driver::Wasapi, input_name: "Speakers".into(), output_name: "Speakers".into(), block: 128, exclusive: Some(true) };
        let other = Device { driver: Driver::Asio, input_name: "X-USB".into(), output_name: "X-USB".into(), block: 128, exclusive: Some(false) };
        assert_eq!(exclusive_change(&flex, None), Some(true));
        assert_eq!(exclusive_change(&flex, Some(false)), Some(true));
        assert_eq!(exclusive_change(&flex, Some(true)), None, "no change, no write");
        let undecided = Device { exclusive: None, ..flex };
        assert_eq!(exclusive_change(&undecided, Some(true)), None, "null means the file decides: nothing to write");
        assert_eq!(exclusive_change(&wasapi, None), None, "a WASAPI endpoint is shared only");
        assert_eq!(exclusive_change(&other, None), None, "another driver decides for itself");
    }
}
