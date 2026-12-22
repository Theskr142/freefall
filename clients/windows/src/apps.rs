//! Which Start menu app an `open "name"` line means. Only decisions live
//! here, so every rule is tested on any OS; nothing in this file starts
//! anything.
//!
//! The name is only compared with the names on the Start menu. It is never
//! a path, an address or a command, and it is never passed on to Windows:
//! the caller starts the [`StartApp`] this returns. No guessing either: a
//! name that fits no app, or two apps, opens nothing.

use std::fmt;

/// One entry of the Start menu, as Windows lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartApp {
    /// The name the user sees.
    pub name: String,
    /// Its AppUserModelID.
    pub id: String,
    /// The full path its shortcut points at; empty for a packaged app.
    pub target: String,
    /// What its shortcut passes to the target; almost always nothing.
    pub arguments: String,
}

/// Why a name opens nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Empty, too long, or not written like the name of an app.
    NotAName,
    /// A command line, a script host or a system tool.
    NeverOpened,
    /// Neither an everyday app nor one the user added.
    NotListed,
    /// No Start menu app has this name.
    NotFound,
    /// More than one Start menu app has this name.
    Ambiguous,
    /// Its shortcut passes arguments that Freefall does not know.
    WithArguments,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refusal::NotAName => "bad_command: open takes the name of an app as the Start menu shows it",
            Refusal::NeverOpened => "bad_command: Freefall does not open command lines, scripts or system tools",
            Refusal::NotListed => "bad_command: this app is not on the list of apps Freefall may open",
            Refusal::NotFound => "bad_command: no app on the Start menu has this name",
            Refusal::Ambiguous => "bad_command: more than one app on the Start menu has this name",
            Refusal::WithArguments => "bad_command: this app's shortcut starts it with arguments, so Freefall does not",
        })
    }
}

const LONGEST_NAME: usize = 80;

/// Everyday apps, with the other names people use for them. The user can add
/// more; `NEVER` wins over both.
const EVERYDAY: &[&[&str]] = &[
    &["calculator", "calc"],
    &["calendar"],
    &["camera"],
    &["clock"],
    &["maps"],
    &["media player"],
    &["notepad"],
    &["paint", "ms paint"],
    &["photos"],
    &["snipping tool"],
    &["sound recorder"],
    &["sticky notes"],
    &["weather"],
    &["microsoft edge", "edge"],
    &["google chrome", "chrome"],
    &["firefox", "mozilla firefox"],
    &["excel", "microsoft excel"],
    &["onenote", "microsoft onenote"],
    &["outlook", "microsoft outlook", "outlook (classic)", "outlook (new)"],
    &["powerpoint", "microsoft powerpoint"],
    &["microsoft teams", "teams"],
    &["word", "microsoft word"],
    &["libreoffice calc"],
    &["libreoffice impress"],
    &["libreoffice writer"],
    &["spotify"],
    &["vlc media player", "vlc"],
    &["whatsapp"],
    &["zoom", "zoom workplace"],
];

/// The everyday apps that come with Windows, by the package they are in: their
/// Start menu name depends on the language of Windows (Calculator is Rechner
/// in German). The ending is Microsoft's own; Windows gives it to no one else.
const FROM_WINDOWS: &[(&str, &str)] = &[
    ("calculator", "microsoft.windowscalculator_8wekyb3d8bbwe"),
    ("camera", "microsoft.windowscamera_8wekyb3d8bbwe"),
    ("clock", "microsoft.windowsalarms_8wekyb3d8bbwe"),
    ("maps", "microsoft.windowsmaps_8wekyb3d8bbwe"),
    ("media player", "microsoft.zunemusic_8wekyb3d8bbwe"),
    ("notepad", "microsoft.windowsnotepad_8wekyb3d8bbwe"),
    ("paint", "microsoft.paint_8wekyb3d8bbwe"),
    ("photos", "microsoft.windows.photos_8wekyb3d8bbwe"),
    ("snipping tool", "microsoft.screensketch_8wekyb3d8bbwe"),
    ("sound recorder", "microsoft.windowssoundrecorder_8wekyb3d8bbwe"),
    ("sticky notes", "microsoft.microsoftstickynotes_8wekyb3d8bbwe"),
    ("weather", "microsoft.bingweather_8wekyb3d8bbwe"),
];

/// Words that mark a command line, a script host or a system tool in a name,
/// an id or a file name. Digits at the end of a word do not count, so
/// `python` is also `python3`.
const NEVER: &[&str] = &[
    "bash",
    "cmd",
    "conhost",
    "cscript",
    "debian",
    "java",
    "javaw",
    "kali",
    "mintty",
    "mmc",
    "msbuild",
    "mshta",
    "msiexec",
    "node",
    "openconsole",
    "perl",
    "php",
    "powershell",
    "prompt",
    "pwsh",
    "python",
    "pythonw",
    "reg",
    "regedit",
    "registry",
    "regsvr",
    "ruby",
    "rundll",
    "schtasks",
    "ssh",
    "terminal",
    "ubuntu",
    "windowsterminal",
    "windowsterminalcanary",
    "windowsterminaldev",
    "windowsterminalpreview",
    "wscript",
    "wsl",
    "wt",
];

/// The same, for names that are only a system tool as a whole.
const NEVER_NAMES: &[&str] = &[
    "component services",
    "computer management",
    "control panel",
    "run",
    "services",
    "task scheduler",
    "windows tools",
];

/// What browsers put in their own Start menu shortcuts. Anything else a
/// shortcut passes on is a command line of its own, and does not open.
const SHORTCUT_ARGUMENTS: &[&str] = &[
    "",
    "--profile-directory=default",
    "--profile-directory=\"default\"",
    "--source-shortcut-location=start-menu",
];

/// Programs whose work is to start other programs, by the file a shortcut
/// points at: the name they go by depends on the language of Windows, and
/// other apps use the same words.
const STARTERS: &[&str] = &[
    "control.exe",
    "explorer.exe",
    "forfiles.exe",
    "pcalua.exe",
    "py.exe",
    "pyw.exe",
    "runas.exe",
    "taskmgr.exe",
];

/// Endings of files that run, install or change something.
const FILE_ENDINGS: &[&str] = &[
    "appinstaller",
    "application",
    "appref-ms",
    "appx",
    "appxbundle",
    "bat",
    "chm",
    "cmd",
    "com",
    "cpl",
    "dll",
    "exe",
    "hta",
    "inf",
    "jar",
    "js",
    "jse",
    "lnk",
    "msc",
    "msi",
    "msix",
    "msixbundle",
    "msp",
    "pif",
    "ps1",
    "psm1",
    "py",
    "pyw",
    "reg",
    "scf",
    "scr",
    "sh",
    "url",
    "vbe",
    "vbs",
    "wsf",
    "wsh",
];

/// The one Start menu app that `asked` names, or why nothing opens. `added`
/// holds the names the user allowed besides the everyday apps.
pub fn find<'a>(asked: &str, start_menu: &'a [StartApp], added: &[String]) -> Result<&'a StartApp, Refusal> {
    let name = app_name(asked)?;
    let everyday = EVERYDAY.iter().any(|names| names.contains(&name.as_str()));
    let named = |wanted: &str| start_menu.iter().filter(|app| fold(&app.name) == wanted).collect();
    let mut hits: Vec<&StartApp> = named(&name);
    if everyday || added.iter().any(|a| fold(a) == name) {
        if hits.is_empty() {
            hits = other_names(&name).flat_map(named).collect();
        }
        if hits.is_empty() {
            hits = start_menu
                .iter()
                .filter(|app| comes_with_windows(app, Some(&name)))
                .collect();
        }
    } else if hits.is_empty() || !hits.iter().all(|app| comes_with_windows(app, None)) {
        // The same answer whether or not such an app is there.
        return Err(Refusal::NotListed);
    }
    if hits.iter().any(|app| !starts_an_app(app)) {
        return Err(Refusal::NeverOpened);
    }
    // A packaged app starts by its id, and nothing is passed on to it. On
    // Windows Server 2022 the entry of Settings has arguments.
    let passes_on =
        |app: &StartApp| !app.target.is_empty() && !SHORTCUT_ARGUMENTS.contains(&fold(&app.arguments).as_str());
    // TortoiseSVN has a "Settings" of its own, a shortcut with arguments. It
    // does not get in the way of the packaged app of that name.
    if hits.iter().any(|app| app.target.is_empty()) {
        hits.retain(|app| !passes_on(app));
    }
    if hits.iter().any(|app| passes_on(app)) {
        return Err(Refusal::WithArguments);
    }
    let first = *hits.first().ok_or(Refusal::NotFound)?;
    // The same app can be listed twice: for the user and for everyone.
    if hits
        .iter()
        .any(|app| fold(&app.id) != fold(&first.id) || fold(&app.target) != fold(&first.target))
    {
        return Err(Refusal::Ambiguous);
    }
    Ok(first)
}

/// The apps [`find`] opens, by the names on the Start menu, for a menu to
/// choose from: in order, each once.
pub fn choices(start_menu: &[StartApp], added: &[String]) -> Vec<String> {
    let opens = |app: &&StartApp| find(&app.name, start_menu, added).is_ok();
    let mut names: Vec<String> = start_menu.iter().filter(opens).map(|app| app.name.clone()).collect();
    names.sort_by_key(|name| fold(name));
    names.dedup_by_key(|name| fold(name));
    names
}

/// `asked`, folded, when it is written like the name of an app and is none of
/// `NEVER`. This needs no Start menu; [`find`] checks the rest.
pub fn app_name(asked: &str) -> Result<String, Refusal> {
    if asked.chars().any(|c| !in_a_name(c)) {
        return Err(Refusal::NotAName);
    }
    let name = fold(asked);
    if name.is_empty()
        || name.chars().count() > LONGEST_NAME
        || name.starts_with(['.', '-'])
        || name.ends_with('.')
        || name.contains(" -")
        || name.contains("..")
        || has_file_ending(&name)
    {
        return Err(Refusal::NotAName);
    }
    if NEVER_NAMES.contains(&name.as_str()) || has_never_word(&name) {
        return Err(Refusal::NeverOpened);
    }
    Ok(name)
}

/// Letters and digits of any script and the few marks app names use. Not
/// here on purpose: slashes, colons, quotes, wildcards, brackets, `$ % & ; |`
/// and their full-width twins, line breaks and invisible characters.
fn in_a_name(c: char) -> bool {
    // Letters to Unicode, blank on the screen: the Hangul fillers.
    if matches!(c, '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}') {
        return false;
    }
    c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '+' | '_' | '(' | ')' | ',' | '!' | '#')
}

fn fold(name: &str) -> String {
    name.trim().to_lowercase()
}

/// The other names the everyday table has for `name`.
fn other_names(name: &str) -> impl Iterator<Item = &'static str> {
    let names = EVERYDAY.iter().find(|names| names.contains(&name)).copied();
    names.unwrap_or_default().iter().copied().filter(move |n| *n != name)
}

/// Whether `app` is one of [`FROM_WINDOWS`]: the one an everyday name means,
/// or any of them.
fn comes_with_windows(app: &StartApp, name: Option<&str>) -> bool {
    let id = fold(&app.id);
    let package = id.split('!').next().unwrap_or_default();
    let means = |first: &str| name.is_none_or(|n| n == first || other_names(n).any(|other| other == first));
    app.target.is_empty() && FROM_WINDOWS.iter().any(|(first, p)| *p == package && means(first))
}

/// A Start menu entry can have any name, so what it starts counts too: a
/// packaged app, or a program on a drive of this PC, and none of `NEVER`.
fn starts_an_app(app: &StartApp) -> bool {
    let file = |path: &str| fold(path.rsplit(['\\', '/']).next().unwrap_or(path));
    let target = file(&app.target);
    let on_a_drive = {
        let mut start = app.target.chars();
        start.next().is_some_and(|c| c.is_ascii_alphabetic()) && start.as_str().starts_with(":\\")
    };
    let known = if app.target.is_empty() {
        is_packaged_id(&app.id)
    } else {
        on_a_drive && target.ends_with(".exe") && !STARTERS.contains(&target.as_str())
    };
    known && !has_never_word(&target) && !has_never_word(&file(&app.id))
}

/// The id of a packaged app: `Name_publisher!App`, the publisher as 13
/// letters and digits. Without a target, only such an id says what starts.
fn is_packaged_id(id: &str) -> bool {
    let parts = id
        .split_once('!')
        .and_then(|(package, app)| Some((package.rsplit_once('_')?, app)));
    parts.is_some_and(|((name, publisher), app)| {
        let plain = |s: &str| !s.is_empty() && !s.contains(['\\', '/', ':', '{']);
        plain(name) && plain(app) && publisher.len() == 13 && publisher.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn has_never_word(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|word| NEVER.contains(&word.trim_end_matches(|c: char| c.is_ascii_digit())))
}

fn has_file_ending(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ending)| FILE_ENDINGS.contains(&ending))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packaged(name: &str, id: &str) -> StartApp {
        StartApp {
            name: name.into(),
            id: id.into(),
            ..StartApp::default()
        }
    }

    fn program(name: &str, target: &str) -> StartApp {
        StartApp {
            name: name.into(),
            id: format!("Made.Up.{}", name.replace(' ', "")),
            target: target.into(),
            ..StartApp::default()
        }
    }

    fn start_menu() -> Vec<StartApp> {
        vec![
            packaged("Calculator", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            packaged("Notepad", "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"),
            packaged("Terminal", "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
            program("Command Prompt", r"C:\Windows\System32\cmd.exe"),
            program(
                "Microsoft Edge",
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            ),
            program("Notepad++", r"C:\Program Files\Notepad++\notepad++.exe"),
            program("Paint.NET", r"C:\Program Files\paint.net\paintdotnet.exe"),
            program("ÜBUNG", r"C:\Apps\uebung.exe"),
        ]
    }

    fn open(asked: &str, added: &[&str]) -> Result<String, Refusal> {
        let added: Vec<String> = added.iter().map(ToString::to_string).collect();
        find(asked, &start_menu(), &added).map(|app| app.name.clone())
    }

    #[test]
    fn everyday_apps_open_by_their_start_menu_name() {
        for (asked, app) in [
            ("Calculator", "Calculator"),
            ("  cALCULATOR ", "Calculator"),
            ("calc", "Calculator"),
            ("notepad", "Notepad"),
            ("Edge", "Microsoft Edge"),
            ("microsoft edge", "Microsoft Edge"),
        ] {
            assert_eq!(open(asked, &[]).as_deref(), Ok(app), "{asked:?}");
        }
    }

    #[test]
    fn a_menu_offers_only_apps_that_open() {
        let mut menu = start_menu();
        // For the user and for everyone; and a second, different Notepad++.
        menu.push(menu[0].clone());
        let added = ["paint.net", "Notepad++", "Terminal", "Command Prompt"].map(String::from);
        assert_eq!(choices(&menu, &[]), ["Calculator", "Microsoft Edge", "Notepad"]);
        let all = ["Calculator", "Microsoft Edge", "Notepad", "Notepad++", "Paint.NET"];
        assert_eq!(choices(&menu, &added), all);
        menu.push(program("Notepad++", r"C:\Apps\other.exe"));
        assert_eq!(choices(&menu, &added), [all[0], all[1], all[2], all[4]]);
    }

    #[test]
    fn other_apps_open_only_once_the_user_added_them() {
        for app in ["Notepad++", "Paint.NET", "ÜBUNG"] {
            assert_eq!(open(app, &[]), Err(Refusal::NotListed), "{app}");
            assert_eq!(open(&app.to_lowercase(), &[app]).as_deref(), Ok(app), "{app}");
        }
        // One added app does not add another.
        assert_eq!(open("Paint.NET", &["Notepad++"]), Err(Refusal::NotListed));
    }

    /// A German Windows. The other apps there keep their names.
    fn german() -> Vec<StartApp> {
        vec![
            packaged("Rechner", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            packaged("Editor", "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"),
            packaged("Terminal", "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
            packaged(
                "Einstellungen",
                "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
            ),
            packaged("Fotos", "Someone.Photos_abcdefghjkmnp!App"),
            program("Uhr", r"C:\Apps\uhr.exe"),
            StartApp {
                target: r"C:\Apps\kamera.exe".into(),
                ..packaged("Kamera", "Microsoft.WindowsCamera_8wekyb3d8bbwe!App")
            },
            program("Eingabeaufforderung", r"C:\Windows\System32\cmd.exe"),
        ]
    }

    #[test]
    fn apps_that_come_with_windows_open_in_its_language_and_in_english() {
        let open = |asked: &str| find(asked, &german(), &[]).map(|app| app.name.clone());
        for (asked, app) in [
            ("Rechner", "Rechner"),
            ("rechner", "Rechner"),
            ("Calculator", "Rechner"),
            ("calc", "Rechner"),
            ("Editor", "Editor"),
            ("Notepad", "Editor"),
        ] {
            assert_eq!(open(asked).as_deref(), Ok(app), "{asked:?}");
        }
        // Not there, or by another maker, or a program of that name.
        for asked in ["Photos", "Camera", "Clock"] {
            assert_eq!(open(asked), Err(Refusal::NotFound), "{asked:?}");
        }
        for asked in ["Fotos", "Uhr", "Einstellungen", "Eingabeaufforderung", "Kamera"] {
            assert_eq!(open(asked), Err(Refusal::NotListed), "{asked:?}");
        }
        assert_eq!(open("Terminal"), Err(Refusal::NeverOpened));
        // An app that goes by the English name is the one that is meant.
        let mut both = german();
        both.push(program("Notepad", r"C:\Apps\notepad.exe"));
        assert_eq!(find("Notepad", &both, &[]).unwrap().name, "Notepad");
        // One name, two apps, one of them unknown: neither opens.
        both.push(program("Rechner", r"C:\Apps\rechner.exe"));
        assert_eq!(find("Rechner", &both, &[]), Err(Refusal::NotListed));
        assert_eq!(find("Rechner", &both, &["Rechner".into()]), Err(Refusal::Ambiguous));
    }

    #[test]
    fn every_app_from_windows_is_an_everyday_one() {
        for (name, package) in FROM_WINDOWS {
            assert!(EVERYDAY.iter().any(|names| names[0] == *name), "{name}");
            assert!(is_packaged_id(&format!("{package}!App")), "{package}");
            assert!(package.ends_with("_8wekyb3d8bbwe") && fold(package) == *package);
            assert_eq!(open(name, &[]).is_ok(), ["calculator", "notepad"].contains(name));
        }
    }

    #[test]
    fn a_close_name_is_not_the_name() {
        for asked in [
            "Calculater",
            "Calculator 2",
            "Calculat",
            "Note pad",
            "Notepad+",
            "Microsoft",
        ] {
            assert_eq!(open(asked, &[]), Err(Refusal::NotListed), "{asked:?}");
        }
        assert_eq!(open("Spotify", &[]), Err(Refusal::NotFound));
        assert_eq!(open("Calculater", &["Calculater"]), Err(Refusal::NotFound));
    }

    #[test]
    fn an_unlisted_name_says_nothing_about_what_is_installed() {
        assert_eq!(open("Paint.NET", &[]), open("Not Installed", &[]));
        assert_eq!(open("Terminal", &[]), open("PowerShell", &[]));
    }

    #[test]
    fn two_apps_of_one_name_open_neither() {
        let one = program("Word", r"C:\Office\WINWORD.EXE");
        let other = program("word", r"D:\Other\word.exe");
        let twice = [one.clone(), one.clone()];
        assert_eq!(find("Word", &twice, &[]), Ok(&one), "the same app listed twice");
        assert_eq!(find("Word", &[one, other], &[]), Err(Refusal::Ambiguous));

        let outlooks = [
            packaged(
                "Outlook (new)",
                "Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows",
            ),
            program("Outlook (classic)", r"C:\Office\OUTLOOK.EXE"),
        ];
        assert_eq!(find("Outlook", &outlooks, &[]), Err(Refusal::Ambiguous));
        assert_eq!(find("Outlook (new)", &outlooks, &[]), Ok(&outlooks[0]));
        assert_eq!(find("outlook (classic)", &outlooks, &[]), Ok(&outlooks[1]));
    }

    /// Even with the exact text on the Start menu and added by the user.
    fn never_opens(asked: &str, why: Refusal) {
        let menu = [packaged(asked, "Made.Up_8wekyb3d8bbwe!App")];
        let added = [asked.to_string()];
        assert_eq!(find(asked, &menu, &added), Err(why), "{asked:?}");
    }

    #[test]
    fn only_the_name_of_an_app_is_taken() {
        let long = "a".repeat(LONGEST_NAME + 1);
        for asked in [
            "",
            "   ",
            &long,
            // Paths.
            r"C:\Windows\System32\calc.exe",
            "C:calc",
            "C:/Windows/notepad",
            r"\\server\share\Notepad",
            r"\\?\C:\Apps\Notepad",
            r"\\.\pipe\Notepad",
            "//server/share",
            r"Apps\Notepad",
            "./Notepad",
            "..",
            "Notepad..",
            "~",
            // Addresses and shell folders.
            "https://example.com",
            "mailto:a@example.com",
            "ms-settings:display",
            "shell:AppsFolder",
            "file:Notepad",
            "Notepad:stream",
            // Files.
            "calc.exe",
            "NOTEPAD.EXE",
            "notepad.exe.",
            "setup.msi",
            "a.bat",
            "a.cmd",
            "a.com",
            "a.vbs",
            "a.js",
            "a.hta",
            "a.lnk",
            "a.ps1",
            "a.url",
            "a.reg",
            "a.scr",
            "a.cpl",
            "a.msc",
            "a.msix",
            "a.appx",
            "a.appref-ms",
            "Node.js",
            // Arguments, quotes, variables and line breaks.
            "Notepad -x",
            "Notepad --x",
            "Notepad /x",
            "-Notepad",
            "\"Notepad\"",
            "'Notepad'",
            "Notepad*",
            "Notepad?",
            "%windir%",
            "$env:windir",
            "Notepad\nCalculator",
            "Notepad\r\n",
            "Notepad\tx",
            "Notepad\0",
            "Notepad`",
            // Characters that look like others, or like nothing.
            "C\u{FF1A}calc",
            "Apps\u{FF3C}Notepad",
            "Apps\u{2215}Notepad",
            "Note\u{200B}pad",
            "Note\u{3164}pad",
            "Note\u{202E}pad",
            "Note\u{00A0}pad",
            "\u{FEFF}Notepad",
            "\u{201C}Notepad\u{201D}",
        ] {
            never_opens(asked, Refusal::NotAName);
        }
    }

    #[test]
    fn a_command_line_is_not_a_name() {
        for asked in [
            "Get-ChildItem; Get-Date",
            "Get-ChildItem && Get-Date",
            "Get-ChildItem || Get-Date",
            "Get-ChildItem | Get-Date",
            "Write-Output ([math]::Pi)",
            "Get-ChildItem | ForEach-Object { $_.Name }",
            r"Get-ChildItem HKLM:\SOFTWARE",
            "Get-Content Env:USERNAME",
            r"Get-Content $HOME\notes.txt",
            r"type %USERPROFILE%\notes.txt",
            r"Get-Content ..\notes.txt",
            "Get-Content ~/notes.txt",
            "whoami /all",
            "ping example.com",
        ] {
            never_opens(asked, Refusal::NotAName);
        }
        // Nothing but letters, dots and spaces: a name, but no app has it.
        for asked in ["systeminfo", "Get-ChildItem", "Get-Content notes.txt"] {
            assert_eq!(find(asked, &start_menu(), &[]), Err(Refusal::NotListed), "{asked:?}");
        }
    }

    #[test]
    fn command_lines_scripts_and_system_tools_never_open() {
        for asked in [
            "cmd",
            "CMD",
            "Command Prompt",
            "Developer Command Prompt for VS 2022",
            "Anaconda Prompt",
            "PowerShell",
            "Windows PowerShell (x86)",
            "PowerShell 7 (x64)",
            "pwsh",
            "Terminal",
            "Terminal Preview",
            "wsl",
            "Ubuntu 24.04 LTS",
            "Git Bash",
            "wscript",
            "cscript",
            "mshta",
            "rundll32",
            "regsvr32",
            "msiexec",
            "regedit",
            "Registry Editor",
            "mmc",
            "schtasks",
            "Task Scheduler",
            "Run",
            "Windows Tools",
            "Control Panel",
            "Python 3.12 (64-bit)",
            "python3",
            "IDLE (Python 3.12 64-bit)",
            "Node.js command prompt",
        ] {
            never_opens(asked, Refusal::NeverOpened);
        }
        // A part of a word is not the word.
        for asked in ["Runner", "Shellfish", "Nodebook", "Terminals", "Prompter"] {
            let menu = [packaged(asked, "Made.Up_8wekyb3d8bbwe!App")];
            assert_eq!(find(asked, &menu, &[asked.to_string()]), Ok(&menu[0]), "{asked:?}");
        }
    }

    #[test]
    fn a_harmless_name_does_not_cover_what_the_entry_starts() {
        let id = |id: &str| packaged("Calculator", id);
        let target = |target: &str| program("Calculator", target);
        for entry in [
            id(""),
            id("NoTarget"),
            id("Microsoft.AutoGenerated.{0A1B2C3D-0000-0000-0000-000000000000}"),
            id("Name!App"),
            id("Name_short!App"),
            id("Name_8wekyb3d8bbwe!"),
            id("_8wekyb3d8bbwe!App"),
            id(r"C:\x_8wekyb3d8bbwe!App"),
            id("Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe!App"),
            id(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\calc.exe"),
            id("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
            id(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\cmd.exe"),
            id(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe"),
            target(r"C:\Windows\System32\cmd.exe"),
            target(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell_ise.exe"),
            target(r"C:\Windows\System32\RUNDLL32.EXE"),
            target(r"C:\Python312\pythonw.exe"),
            target(r"C:\Apps\run.bat"),
            target(r"C:\Apps\page.hta"),
            target(r"C:\Windows\System32\services.msc"),
            target(r"C:\Apps"),
            target(r"\\server\share\calc.exe"),
            target("https://example.com/calc.exe"),
            target("calc.exe"),
            // What Windows Tools points at, whatever it is called.
            target(r"C:\Windows\System32\control.exe"),
            target(r"C:\Windows\explorer.exe"),
            target(r"C:\Windows\System32\Taskmgr.exe"),
            target(r"C:\Windows\py.exe"),
            target(r"C:\Windows\System32\forfiles.exe"),
            // The Run box and other shell folders, and a target that cannot be read.
            target("::{2559A1F3-21D7-11D4-BDAF-00C04F60B9F0}"),
            target("?"),
        ] {
            assert_eq!(
                find("Calculator", std::slice::from_ref(&entry), &[]),
                Err(Refusal::NeverOpened),
                "{entry:?}"
            );
        }
        for entry in [
            id("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            target(r"C:\Windows\System32\calc.exe"),
        ] {
            assert!(
                find("Calculator", std::slice::from_ref(&entry), &[]).is_ok(),
                "{entry:?}"
            );
        }
    }

    /// Its address bar starts programs, like the Run box. Windows lists it
    /// with this target.
    #[test]
    fn file_explorer_does_not_open_even_when_added() {
        let menu = [StartApp {
            id: "Microsoft.Windows.Explorer".into(),
            ..program("File Explorer", "::{52205FD8-5DFB-447D-801A-D0B52F2E83E1}")
        }];
        let added = ["File Explorer".to_string()];
        assert_eq!(find("File Explorer", &menu, &added), Err(Refusal::NeverOpened));
        // The word alone is no reason: this is another app.
        let other = [program("Storage Explorer", r"C:\Apps\StorageExplorer.exe")];
        assert_eq!(
            find("Storage Explorer", &other, &["Storage Explorer".into()]),
            Ok(&other[0])
        );
    }

    #[test]
    fn a_shortcut_with_arguments_of_its_own_does_not_open() {
        let edge = |arguments: &str| StartApp {
            arguments: arguments.into(),
            ..program(
                "Microsoft Edge",
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            )
        };
        // Edge's own shortcut on Windows 11.
        let own = edge("--source-shortcut-location=start-menu");
        assert_eq!(find("Edge", std::slice::from_ref(&own), &[]), Ok(&own));
        for arguments in [
            "https://example.com",
            "--source-shortcut-location=start-menu https://example.com",
            "--load-extension=x",
            "/c x",
            "?",
        ] {
            let menu = [edge(arguments)];
            assert_eq!(find("Edge", &menu, &[]), Err(Refusal::WithArguments), "{arguments:?}");
            // Nor when the same app is there without them.
            assert_eq!(
                find("Edge", &[own.clone(), menu[0].clone()], &[]),
                Err(Refusal::WithArguments)
            );
        }
        // A packaged app starts by its id, without them.
        let settings = [StartApp {
            name: "Settings".into(),
            id: "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel".into(),
            arguments: "page=Home".into(),
            ..Default::default()
        }];
        let added = ["Settings".to_string()];
        assert_eq!(find("Settings", &settings, &added), Ok(&settings[0]));
        // Beside another program's shortcut of that name, as TortoiseSVN has.
        let svn = |arguments: &str| StartApp {
            arguments: arguments.into(),
            ..program("Settings", r"C:\Program Files\TortoiseSVN\bin\TortoiseProc.exe")
        };
        let menu = [svn("/command:settings"), settings[0].clone()];
        assert_eq!(find("Settings", &menu, &added), Ok(&menu[1]));
        assert_eq!(find("Settings", &menu[..1], &added), Err(Refusal::WithArguments));
        // Two that could both open are still two.
        let menu = [svn(""), settings[0].clone()];
        assert_eq!(find("Settings", &menu, &added), Err(Refusal::Ambiguous));
    }

    #[test]
    fn the_tables_are_written_the_way_they_are_compared() {
        let mut seen = std::collections::HashSet::new();
        for name in EVERYDAY.iter().copied().flatten() {
            assert_eq!(app_name(name).as_deref(), Ok(*name));
            assert!(seen.insert(*name), "{name} is there twice");
        }
        for word in NEVER
            .iter()
            .chain(NEVER_NAMES)
            .chain(STARTERS)
            .chain(FILE_ENDINGS)
            .chain(SHORTCUT_ARGUMENTS)
        {
            assert_eq!(fold(word), **word);
        }
    }
}
