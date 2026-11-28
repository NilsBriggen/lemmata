//! Opens the user's terminal with an install command waiting for
//! confirmation. Nothing runs until the user presses Enter there, and sudo
//! asks for the password in the terminal, never in Lemmata.

use std::process::Command;

/// Shown in the terminal before the command runs. `$1` is the command.
#[cfg(any(unix, test))]
const CONFIRM_SCRIPT: &str = r#"printf '\nLemmata wants to run:\n\n    %s\n\nPress Enter to run it, or close this window to cancel. ' "$1"; read -r _; eval "$1"; status=$?; printf '\nFinished (exit code %s). Go back to Lemmata and click Check again or Recompile.\nPress Enter to close. ' "$status"; read -r _"#;

fn validate_command(command: &str) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("The install command is empty.".into());
    }
    if command
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '\0') || c.is_control())
    {
        return Err("The install command contains unsupported control characters.".into());
    }
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn escape_applescript_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn macos_applescript(command: &str) -> Result<String, String> {
    validate_command(command)?;
    let quoted = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    let shell = format!(
        "bash -c {} lemmata {}",
        quoted(CONFIRM_SCRIPT),
        quoted(command)
    );
    Ok(format!(
        "tell application \"Terminal\"\nactivate\ndo script \"{}\"\nend tell",
        escape_applescript_string(&shell)
    ))
}

/// Terminals to try on Linux, with the flag that runs a command.
#[cfg(all(unix, not(target_os = "macos")))]
const LINUX_TERMINALS: &[(&str, &[&str])] = &[
    ("x-terminal-emulator", &["-e"]),
    ("kgx", &["--"]),
    ("gnome-terminal", &["--"]),
    ("konsole", &["-e"]),
    ("kitty", &[]),
    ("alacritty", &["-e"]),
    ("foot", &[]),
    ("ghostty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("xfce4-terminal", &["-x"]),
    ("xterm", &["-e"]),
];

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_flags_for(term: &str) -> Vec<&'static str> {
    let base = std::path::Path::new(term)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(term);
    LINUX_TERMINALS
        .iter()
        .find(|(name, _)| *name == base)
        .map_or_else(|| vec!["-e"], |(_, flags)| flags.to_vec())
}

#[cfg(unix)]
fn reap_in_background(mut child: std::process::Child) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = child.wait();
    })
}

pub fn open_with_command(command: &str) -> Result<(), String> {
    validate_command(command)?;
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut candidates: Vec<(String, Vec<&str>)> = Vec::new();
        if let Ok(t) = std::env::var("TERMINAL")
            && !t.trim().is_empty()
        {
            let flags = linux_flags_for(&t);
            candidates.push((t, flags));
        }
        candidates.extend(
            LINUX_TERMINALS
                .iter()
                .map(|(t, a)| (t.to_string(), a.to_vec())),
        );
        for (term, flags) in candidates {
            let Ok(path) = which::which(&term) else {
                continue;
            };
            if let Ok(child) = lemmata_env::host(&mut Command::new(path))
                .args(flags)
                .args(["bash", "-c", CONFIRM_SCRIPT, "lemmata", command])
                .spawn()
            {
                let _ = reap_in_background(child);
                return Ok(());
            }
        }
        Err("No terminal app was found. Copy the command and run it in your terminal.".into())
    }
    #[cfg(target_os = "macos")]
    {
        // Terminal.app runs `do script` text in a new window.
        let apple = macos_applescript(command)?;
        let child = Command::new("osascript")
            .args(["-e", &apple])
            .spawn()
            .map_err(|e| format!("Could not open Terminal: {e}"))?;
        let _ = reap_in_background(child);
        Ok(())
    }
    #[cfg(windows)]
    {
        // Pass the command through an environment variable so quotes or shell characters in
        // `command` cannot break the outer `cmd /k` quoting.
        Command::new("cmd")
            .env("LEMMATA_INSTALL_CMD", command)
            .args([
                "/c",
                "start",
                "Lemmata",
                "cmd",
                "/v:on",
                "/k",
                "echo Lemmata wants to run:& echo.& echo     !LEMMATA_INSTALL_CMD!& echo.& echo Press any key to run it, or close this window to cancel.& pause >nul& call !LEMMATA_INSTALL_CMD!& echo.& pause",
            ])
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not open a terminal: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn reaps_spawned_child_in_background() {
        let child = Command::new("true").spawn().unwrap();
        reap_in_background(child).join().unwrap();
    }

    #[test]
    fn rejects_newlines_nul_and_control_characters() {
        for bad in [
            "",
            "   ",
            "foo\n\" \ndo shell script \"id\"",
            "foo\rbar",
            "foo\0bar",
            "foo\x1b[31mbar",
            "foo\u{9b}2J",
        ] {
            assert!(open_with_command(bad).is_err(), "accepted {bad:?}");
            assert!(
                macos_applescript(bad).is_err(),
                "applescript accepted {bad:?}"
            );
        }
    }

    #[test]
    fn applescript_escapes_quotes_and_keeps_do_script_single_line() {
        let script = macos_applescript("pip install Pygments").unwrap();
        let lines: Vec<&str> = script.lines().collect();
        assert_eq!(lines.len(), 4, "{script}");
        assert_eq!(lines[0], "tell application \"Terminal\"");
        assert_eq!(lines[1], "activate");
        assert!(lines[2].starts_with("do script \""));
        assert!(lines[2].ends_with('"'));
        assert!(lines[2].contains("pip install Pygments"));
        assert_eq!(lines[3], "end tell");

        // Quotes and backslashes inside an allowlisted command cannot break out of do script.
        let with_quotes = macos_applescript(r#"echo "hi" \ ok"#).unwrap();
        assert_eq!(with_quotes.lines().count(), 4);
        assert!(with_quotes.contains(r#"\"hi\""#));
        assert!(with_quotes.contains(r"\\"));
    }
}
