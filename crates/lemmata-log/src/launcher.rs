//! Explains a build that stopped before TeX wrote a log: latexmk could not
//! start, or its wrapper refused to run. Its own output is all there is.

use crate::{Diagnostic, Fix, Kind, Severity};
use regex::Regex;
use std::sync::LazyLock;

const PERL_COMMAND: &str = "winget install StrawberryPerl.StrawberryPerl";

static MISSING_PERL_MODULE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)Can't locate (\S+?)(?:\s+in\s+@INC|\s|$)").unwrap());

/// `output` is the tail of latexmk's stdout and stderr.
pub fn launcher_failure(output: &str) -> Diagnostic {
    launcher_failure_for(output, cfg!(windows))
}

fn launcher_failure_for(output: &str, is_windows: bool) -> Diagnostic {
    let text = output.trim();
    let lower = text.to_ascii_lowercase();
    let (message, hint, fix) = if let Some(c) = MISSING_PERL_MODULE.captures(text) {
        let file = &c[1];
        let module = file
            .strip_suffix(".pm")
            .map(|m| m.replace('/', "::"))
            .unwrap_or_else(|| file.to_string());
        (
            format!("latexmk needs the Perl module {module} ({file}), which was not found."),
            Some(format!(
                "Perl is installed, but the {module} module is missing from @INC. Install it via your system package manager or CPAN (for example `cpanm {module}`), then compile again."
            )),
            None,
        )
    } else if mentions_perl(&lower) {
        if is_windows {
            (
                "latexmk needs Perl, and Perl was not found.".to_string(),
                Some("MiKTeX does not include Perl. Install it, then restart Lemmata so it picks up the new PATH.".to_string()),
                Some(Fix {
                    explanation: "Install Perl (latexmk is a Perl script).".into(),
                    command: Some(PERL_COMMAND.into()),
                    package: None,
                    action: None,
                }),
            )
        } else {
            (
                "latexmk needs Perl, and Perl was not found.".to_string(),
                Some("Install Perl using your system package manager, make sure it is on your PATH, and restart Lemmata.".to_string()),
                None,
            )
        }
    } else if mentions_app_control(&lower) {
        (
            "Windows blocked a program that latexmk needs.".to_string(),
            Some(
                "An application control policy (Smart App Control, AppLocker or similar) refuses to run it, often Perl. Lemmata then builds with the TeX engine directly. To use latexmk, someone with admin rights has to allow the blocked program; turning Smart App Control off for this is permanent until Windows is reinstalled, so it is not recommended."
                    .to_string(),
            ),
            None,
        )
    } else if lower.contains("miktex")
        && (lower.contains("install missing")
            || lower.contains("auto-install")
            || lower.contains("on-the-fly"))
    {
        (
            "MiKTeX wants to install a missing package but cannot ask.".to_string(),
            Some("Open MiKTeX Console, Settings, and set \"Install missing packages on-the-fly\" to Always. Then compile again.".to_string()),
            Some(Fix {
                explanation: "Turn on unattended package installation.".into(),
                command: Some("initexmf --set-config-value [MPM]AutoInstall=1".into()),
                package: None,
                action: None,
            }),
        )
    } else if mentions_miktex_updates(&lower) {
        (
            format!("MiKTeX says it has not checked for updates, which can stop its tools:\n{text}"),
            Some("MiKTeX may stop its tools until its package database has been refreshed (it prints this line on every run, so it is not always the cause). Open MiKTeX Console, choose Updates, and check for updates (installing them is optional). Then compile again.".to_string()),
            Some(Fix {
                explanation: "Refresh MiKTeX's package database from a terminal (the same as Check for updates in MiKTeX Console).".into(),
                command: Some("miktex packages update-package-database".into()),
                package: None,
                action: None,
            }),
        )
    } else if text.is_empty() {
        (
            "latexmk stopped before TeX produced a log, and printed nothing.".to_string(),
            Some("Run latexmk in a terminal in the project folder to see why.".to_string()),
            None,
        )
    } else {
        (
            format!("latexmk stopped before TeX produced a log:\n{text}"),
            None,
            None,
        )
    };
    Diagnostic {
        severity: Severity::Error,
        kind: Kind::Other,
        file: None,
        line: None,
        message,
        hint,
        fix,
        secondary: false,
    }
}

/// Windows error 4551: "an application control policy has blocked this file",
/// in the user's language (the number is the same in all of them).
fn mentions_app_control(lower: &str) -> bool {
    lower.contains("application control")
        || lower.contains("anwendungssteuerung")
        || lower.contains("error 4551")
        || lower.contains("result: 4551")
}

/// MiKTeX's "you have not checked for updates" stop. Its line mentioning updates is printed on
/// every run, so only the marker "major issue" (English in every language) counts.
fn mentions_miktex_updates(lower: &str) -> bool {
    lower.contains("miktex") && (lower.contains("major issue") || lower.contains("update required"))
}

fn mentions_perl(lower: &str) -> bool {
    lower.contains("perl")
        && (lower.contains("not found")
            || lower.contains("not recognized")
            || lower.contains("nicht gefunden")
            || lower.contains("introuvable")
            || lower.contains("cannot find")
            || lower.contains("can't find")
            || lower.contains("script engine")
            || lower.contains("no such file")
            || lower.contains("not installed"))
        || lower.contains("script engine")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_perl_gets_the_winget_command_on_windows_only() {
        let win =
            launcher_failure_for("MiKTeX: The perl script engine could not be found.\n", true);
        assert!(win.message.contains("Perl"));
        assert!(win.hint.as_deref().unwrap().contains("MiKTeX"));
        assert_eq!(win.fix.unwrap().command.as_deref(), Some(PERL_COMMAND));

        let unix = launcher_failure_for("env: 'perl': No such file or directory\n", false);
        assert!(unix.message.contains("Perl"));
        assert!(!unix.hint.as_deref().unwrap().contains("MiKTeX"));
        assert!(!unix.hint.as_deref().unwrap().contains("winget"));
        assert!(unix.fix.is_none());
    }

    #[test]
    fn perl_module_errors_get_dedicated_diagnostic_without_winget() {
        for is_windows in [false, true] {
            let d = launcher_failure_for(
                "Can't locate File/HomeDir.pm in @INC (you may need to install the File::HomeDir module)",
                is_windows,
            );
            assert!(d.message.contains("Perl"), "{}", d.message);
            assert!(d.message.contains("File::HomeDir"), "{}", d.message);
            assert!(d.message.contains("File/HomeDir.pm"), "{}", d.message);
            assert!(d.fix.is_none(), "{d:?}");
            let h = d.hint.as_deref().unwrap();
            assert!(!h.contains("winget"), "{h}");
            assert!(!h.contains("MiKTeX"), "{h}");
        }

        let simple = launcher_failure("Can't locate Foo.pm in @INC");
        assert!(simple.message.contains("Perl"));
        assert!(simple.message.contains("Foo"));
        assert!(simple.fix.is_none());
    }

    #[test]
    fn miktex_update_prompt_points_at_the_console() {
        let d = launcher_failure("major issue: So far, you have not checked for MiKTeX updates.");
        assert!(d.hint.unwrap().contains("MiKTeX Console"));
    }

    #[test]
    fn the_german_update_prompt_from_the_bug_report_is_recognised() {
        let text = "Entschuldigung, aber latexmk.exe schlug fehl.\n\nlatexmk: major issue: Bis jetzt haben Sie noch nicht nach MiKTeX-Updates gesucht.";
        let d = launcher_failure(text);
        assert!(d.message.contains("checked for updates"));
        assert_eq!(
            d.fix.unwrap().command.as_deref(),
            Some("miktex packages update-package-database")
        );
    }

    #[test]
    fn a_blocked_perl_is_not_blamed_on_missing_updates() {
        // MiKTeX prints the update line at the end of every run, whatever went wrong.
        let text = "FATAL latexmk - Windows API error 4551: Eine Anwendungssteuerungsrichtlinie hat diese Datei blockiert.\nERROR latexmk - major issue: Bis jetzt haben Sie noch nicht nach MiKTeX-Updates gesucht.";
        let d = launcher_failure(text);
        assert!(d.message.contains("blocked"), "{}", d.message);
        assert!(d.fix.is_none());
        // On its own, the update line still gets its own explanation.
        assert!(launcher_failure("ERROR latexmk - major issue: Bis jetzt haben Sie noch nicht nach MiKTeX-Updates gesucht.").message.contains("checked for updates"));
    }

    #[test]
    fn a_fatal_error_beside_an_update_line_shows_its_own_text() {
        let d = launcher_failure(
            "MiKTeX-Updates sind verfügbar\nFATAL latexmk - The system cannot find the file specified",
        );
        assert!(d.message.contains("cannot find the file"), "{}", d.message);
        assert!(d.fix.is_none());
    }

    #[test]
    fn auto_install_prompt() {
        let d = launcher_failure("MiKTeX cannot install missing packages on-the-fly here");
        assert!(d.fix.unwrap().command.unwrap().contains("AutoInstall"));
    }

    #[test]
    fn unknown_output_is_shown_and_empty_output_is_explained() {
        assert!(launcher_failure("boom").message.contains("boom"));
        assert!(launcher_failure("  ").message.contains("printed nothing"));
    }
}
