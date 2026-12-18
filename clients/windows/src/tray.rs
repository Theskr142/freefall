//! Decisions for `freefall-tray`, the Windows tray app (the Mac menu bar
//! app's counterpart). OS-neutral and tested on any OS; the Win32 window,
//! tray icon and Credential Manager calls are in `src/bin/tray.rs`.
//!
//! The tray app does not run sessions itself: each task runs the
//! `freefall-windows` client next to it, so consent, the disclosure, Esc
//! twice, Private mode and the owner proof are the client's own. The tray
//! starts one brain with an owner token and hands the token to every run.

use std::path::{Path, PathBuf};

/// The modes the task window offers, in its order. Drive is not offered:
/// this build refuses it.
pub const MODES: [(&str, &str); 3] = [
    ("Dry-run: plan and show, touch nothing", "dry-run"),
    ("Background: act in the Private app only", "background"),
    ("Guide: point, you click", "guide"),
];

/// How a task is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Typed in the task field.
    Text,
    /// Push to talk: the microphone until the user presses Talk again.
    Talk,
    /// Live: screen and microphone stream to the Live model until stopped.
    Live,
}

/// One request from the task window.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub kind: Kind,
    pub task: String,
    pub mode: String,
    pub private: String,
    /// Live only: the Live model (empty: the brain's default) and whether it speaks.
    pub live_provider: String,
    pub speak: bool,
}

/// How long a run may last: a typed or spoken task, or a Live session.
pub const TASK_SECONDS: u32 = 300;
pub const LIVE_SECONDS: u32 = 1800;

/// Where a planner's key lives, for the vendors the Settings window can
/// store a key for (as the brain's DEFAULT_KEY_ENVS, first name).
pub fn key_env(provider: &str) -> Option<&'static str> {
    let vendor = provider.split(':').next()?.trim().to_ascii_lowercase();
    Some(match vendor.as_str() {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "gemini" => "GEMINI_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        "deepseek" => "DEEPSEEK_API_KEY",
        "vercel" => "AI_GATEWAY_API_KEY",
        "openai-compatible" => "OPENAI_COMPATIBLE_API_KEY",
        "ollama" => "OLLAMA_API_KEY",
        _ => return None,
    })
}

/// Where a Live model's key lives (the brain's LIVE_VENDORS).
pub fn live_key_env(spec: &str) -> Option<&'static str> {
    let vendor = spec.split(':').next()?.trim().to_ascii_lowercase();
    Some(match vendor.as_str() {
        "gemini-live" | "gemini" | "gemini-duplex" => "GEMINI_API_KEY",
        "openai-realtime" | "realtime" | "openai" => "OPENAI_API_KEY",
        "qwen" | "qwen-omni" | "dashscope" => "DASHSCOPE_API_KEY",
        _ => return None,
    })
}

/// Every key the tray may have stored, so the brain gets them all.
pub const KEY_ENVS: [&str; 9] = [
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "OPENROUTER_API_KEY",
    "DEEPSEEK_API_KEY",
    "AI_GATEWAY_API_KEY",
    "OPENAI_COMPATIBLE_API_KEY",
    "OLLAMA_API_KEY",
    "DASHSCOPE_API_KEY",
];

/// The Credential Manager entry for one key (a generic credential of the
/// signed-in user, as the Mac app's Keychain item).
pub fn credential_target(env: &str) -> String {
    format!("Freefall/{env}")
}

/// A planner spec the brain accepts: `vendor:model`, one line, no spaces
/// around the colon. Empty is allowed (the brain's own default).
pub fn check_provider(spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(String::new());
    }
    match spec.split_once(':') {
        Some((v, m)) if !v.trim().is_empty() && !m.trim().is_empty() && !spec.chars().any(char::is_whitespace) => {
            Ok(spec.to_string())
        }
        _ => Err(format!(
            "\"{spec}\" is not vendor:model. Examples: openrouter:anthropic/claude-haiku-5.5, ollama:qwen3.5"
        )),
    }
}

/// The client's arguments for one request, once the user said yes to the
/// recipients in the tray's dialog: `--yes` carries that answer. Drive is
/// refused in this build. Confirmations are denied, as in the headless
/// client.
pub fn client_args(brain: &str, r: &Request) -> Result<Vec<String>, String> {
    if r.mode == "drive" {
        return Err("Drive is off in this build.".into());
    }
    let task = r.task.trim();
    if r.kind == Kind::Text && task.is_empty() {
        return Err("Type what Freefall should do first, or press Talk and say it.".into());
    }
    let private = r.private.trim();
    if r.mode == "background" && private.is_empty() {
        return Err(
            "Background mode acts in one app only: name it under \"Only this app\" (for example notepad).".into(),
        );
    }
    let mut args: Vec<String> = vec!["--brain".into(), brain.into(), "--mode".into(), r.mode.clone()];
    let seconds = match r.kind {
        Kind::Text => {
            args.extend(["--text".into(), task.into()]);
            TASK_SECONDS
        }
        Kind::Talk => {
            args.push("--voice".into());
            TASK_SECONDS
        }
        Kind::Live => {
            args.push("--live".into());
            if !r.live_provider.trim().is_empty() {
                args.extend(["--live-provider".into(), r.live_provider.trim().into()]);
            }
            if r.speak {
                args.push("--speak".into());
            }
            LIVE_SECONDS
        }
    };
    if !private.is_empty() {
        args.extend(["--private".into(), private.trim_end_matches(".exe").into()]);
    }
    args.extend([
        "--seconds".into(),
        seconds.to_string(),
        "--yes".into(),
    ]);
    Ok(args)
}

/// The connection check's line naming where the screen, text and audio go
/// (the client prints it from the brain's `session.created`).
pub fn recipients(output: &str) -> Option<String> {
    output
        .lines()
        .find(|l| l.starts_with("hosted services"))
        .map(|l| l.trim().to_string())
}

/// Said first when the tray uses a brain it did not start (no owner token).
pub const UNVERIFIED_BRAIN: &str = "Freefall did not start the brain at this address: it was already running \
     and cannot prove it is Freefall's. What you share goes to whatever program answers there.";

/// The question the tray asks before a run sends anything. `unverified`:
/// the tray did not start the brain, so nothing proves who receives it.
pub fn consent_question(recipients: &str, private: &str, kind: Kind, unverified: bool) -> String {
    let screen = if private.trim().is_empty() {
        "your full screen (display 1)".to_string()
    } else {
        format!("only the windows of {} (Private mode)", private.trim())
    };
    let what = match kind {
        Kind::Text => screen,
        Kind::Talk => format!("{screen}, your microphone until you press Talk again,"),
        Kind::Live => format!("{screen}, your microphone until you stop Live,"),
    };
    let warning = if unverified {
        format!("{UNVERIFIED_BRAIN}\n\n")
    } else {
        String::new()
    };
    format!(
        "{warning}This task shares {what} and the text of that app with the brain on this computer while it runs.\n\n\
         {recipients}\n\nEsc twice stops everything. Start the task?"
    )
}

/// The client next to the tray (`bin\` in an install, `target\<profile>\`
/// in a cargo build).
pub fn client_exe(tray_exe: &Path) -> PathBuf {
    tray_exe.with_file_name("freefall-windows.exe")
}

/// The settings file: only the planner choice (keys go to Credential Manager).
pub fn settings_path(app_data: &Path) -> PathBuf {
    app_data.join("Freefall").join("tray-provider.txt")
}

/// The other settings, one file each: the Live model and the speech-to-text.
pub fn live_path(app_data: &Path) -> PathBuf {
    app_data.join("Freefall").join("tray-live.txt")
}

pub fn stt_path(app_data: &Path) -> PathBuf {
    app_data.join("Freefall").join("tray-stt.txt")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_vendor_names_its_key() {
        assert_eq!(
            key_env("openrouter:anthropic/claude-haiku-5.5"),
            Some("OPENROUTER_API_KEY")
        );
        assert_eq!(key_env("Anthropic:claude"), Some("ANTHROPIC_API_KEY"));
        assert_eq!(key_env("lmstudio:x"), None);
        for env in KEY_ENVS {
            assert!(env.ends_with("_API_KEY"));
        }
        assert_eq!(credential_target("OPENAI_API_KEY"), "Freefall/OPENAI_API_KEY");
    }

    #[test]
    fn a_provider_is_vendor_colon_model() {
        assert_eq!(check_provider("  ollama:qwen3.5 ").unwrap(), "ollama:qwen3.5");
        assert_eq!(check_provider("").unwrap(), "");
        assert!(check_provider("gpt").is_err());
        assert!(check_provider("openai:").is_err());
        assert!(check_provider("openai: gpt").is_err());
    }

    fn req(kind: Kind, task: &str, mode: &str, private: &str) -> Request {
        Request {
            kind,
            task: task.into(),
            mode: mode.into(),
            private: private.into(),
            live_provider: String::new(),
            speak: false,
        }
    }

    #[test]
    fn a_task_becomes_the_clients_arguments() {
        let a = client_args("ws://b", &req(Kind::Text, " open the File menu ", "dry-run", "")).unwrap();
        assert_eq!(
            a,
            [
                "--brain",
                "ws://b",
                "--mode",
                "dry-run",
                "--text",
                "open the File menu",
                "--seconds",
                "300",
                "--yes"
            ]
        );
        let b = client_args("ws://b", &req(Kind::Text, "t", "background", "notepad.exe")).unwrap();
        assert!(b.windows(2).any(|w| w == ["--private", "notepad"]));
        assert!(client_args("ws://b", &req(Kind::Text, "  ", "dry-run", "")).is_err());
        assert!(
            client_args("ws://b", &req(Kind::Text, "t", "background", ""))
                .unwrap_err()
                .contains("one app")
        );
    }

    #[test]
    fn talk_live_and_drive_arguments() {
        let talk = client_args("ws://b", &req(Kind::Talk, "", "dry-run", "")).unwrap();
        assert!(talk.contains(&"--voice".to_string()) && !talk.contains(&"--text".to_string()));
        let mut live = req(Kind::Live, "", "dry-run", "");
        live.live_provider = "gemini-live:gemini-live-1".into();
        live.speak = true;
        let l = client_args("ws://b", &live).unwrap();
        assert!(
            l.windows(2)
                .any(|w| w == ["--live-provider", "gemini-live:gemini-live-1"])
        );
        assert!(l.contains(&"--speak".to_string()) && l.windows(2).any(|w| w == ["--seconds", "1800"]));
        assert!(
            client_args("ws://b", &req(Kind::Text, "t", "drive", "notepad"))
                .unwrap_err()
                .contains("off in this build")
        );
        assert!(MODES.iter().all(|m| m.1 != "drive"), "Drive is not offered");
    }

    #[test]
    fn live_models_name_their_key_and_no_confirmation_is_asked() {
        let a = client_args("ws://b", &req(Kind::Text, "t", "dry-run", "")).unwrap();
        assert!(!a.contains(&"--confirm".to_string()), "confirmations stay denied");
        assert_eq!(live_key_env("gemini-live:gemini-live-1"), Some("GEMINI_API_KEY"));
        assert_eq!(live_key_env("openai-realtime:x"), Some("OPENAI_API_KEY"));
        assert_eq!(live_key_env("fake"), None);
    }

    #[test]
    fn the_recipients_line_is_found_and_asked_about() {
        let out = "session s_1 with freefall/0.2\nhosted services the brain sends screen, text or audio to: Anthropic (planner)\nconnected";
        let r = recipients(out).unwrap();
        assert!(r.contains("Anthropic"));
        assert_eq!(recipients("connected"), None);
        let q = consent_question(&r, "", Kind::Text, false);
        assert!(q.contains("full screen") && q.contains("Anthropic") && q.contains("Esc twice"));
        assert!(consent_question(&r, "notepad", Kind::Text, false).contains("only the windows of notepad"));
        assert!(consent_question(&r, "", Kind::Talk, false).contains("your microphone until you press Talk again"));
        assert!(consent_question(&r, "", Kind::Live, false).contains("your microphone until you stop Live"));
        assert!(!q.contains(UNVERIFIED_BRAIN));
        assert!(consent_question(&r, "", Kind::Text, true).starts_with(UNVERIFIED_BRAIN));
    }

    #[test]
    fn the_client_sits_next_to_the_tray() {
        let t = Path::new("C:/Program Files/Freefall/bin/freefall-tray.exe");
        assert_eq!(
            client_exe(t),
            Path::new("C:/Program Files/Freefall/bin/freefall-windows.exe")
        );
        assert!(settings_path(Path::new("C:/A")).ends_with("Freefall/tray-provider.txt"));
    }
}
