//! Background mode for raw lines (click X Y, type, press): window messages
//! posted to the bound target only, pure. The user's pointer never moves and
//! nothing goes to the foreground app: each message is posted to a window
//! the real backend has checked belongs to the target instance (the window
//! under the point for mouse messages, the target's focused window for keys).
//!
//! Element lines (press #N, type #N, focus #N) do not come here: they go
//! through UI Automation patterns ([`crate::uia`]), which is the preferred
//! path. Posted messages do not change the keyboard state, so shortcuts with
//! modifiers (ctrl+s) are refused here: they need drive mode.

use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;

use crate::keys::{self, Vk};

pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_CHAR: u32 = 0x0102;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_MOUSEHWHEEL: u32 = 0x020E;
pub const MK_LBUTTON: usize = 0x0001;
pub const MK_RBUTTON: usize = 0x0002;
pub const MK_MBUTTON: usize = 0x0010;

/// One message to post. Mouse messages carry the global point; the backend
/// finds the window under it, checks its owner and converts to client
/// coordinates (wheel messages keep screen coordinates, as Windows does).
/// `TypedKey` is a Return or Tab inside typed text, see `typed_key`.
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Mouse { msg: u32, x: f64, y: f64, wparam: usize },
    Wheel { msg: u32, x: f64, y: f64, delta: i16 },
    Key { msg: u32, vk: u16 },
    TypedKey { vk: u16 },
    Char { unit: u16 },
    Sleep { ms: u64 },
}

fn button_msgs(b: Button) -> (u32, u32, usize) {
    match b {
        Button::Left => (WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON),
        Button::Right => (WM_RBUTTONDOWN, WM_RBUTTONUP, MK_RBUTTON),
        Button::Middle => (WM_MBUTTONDOWN, WM_MBUTTONUP, MK_MBUTTON),
    }
}

const MODIFIER_NAMES: [&str; 12] = [
    "cmd",
    "win",
    "rightcmd",
    "shift",
    "rightshift",
    "control",
    "ctrl",
    "rightcontrol",
    "option",
    "alt",
    "rightoption",
    "fn",
];

/// No drags in Background. A press and a release with no way between them draws,
/// selects and moves nothing in most apps. Posted moves would be worse: where
/// something can be picked up (a file, a link, selected text) Windows starts a
/// real drag, which ends at once and drops it under the user's own pointer.
const NO_DRAG: &str = "background_drag: a mouse button cannot be held down in Background mode";

/// The messages for planned events. Mouse events need a point first (every
/// planned click starts with a move); modifier keys and drags are refused.
pub fn messages(events: &[PlannedEvent]) -> Result<Vec<Msg>, String> {
    let mut out = Vec::new();
    let mut at: Option<(f64, f64)> = None;
    let mut buttons = 0usize;
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => {
                // A posted button down and up land in whichever windows are
                // under their points: a drag could leave the down unmatched
                // in one child window. The whole plan is refused before
                // anything is posted.
                if buttons != 0 {
                    return Err(NO_DRAG.into());
                }
                at = Some((*x, *y));
            }
            PlannedEvent::MouseDown { button } | PlannedEvent::MouseUp { button } => {
                let (x, y) = at.ok_or(NO_DRAG)?; // `hold mouse` comes alone
                let (down, up, mk) = button_msgs(*button);
                let msg = if matches!(e, PlannedEvent::MouseDown { .. }) {
                    buttons |= mk;
                    down
                } else {
                    buttons &= !mk;
                    up
                };
                out.push(Msg::Mouse {
                    msg,
                    x,
                    y,
                    wparam: buttons,
                });
            }
            PlannedEvent::Scroll { dx, dy } => {
                let (x, y) = at.ok_or("bad_command: no point for the scroll")?;
                // Same units and signs as drive mode's SendInput records (keys::records).
                let (Some(up), Some(left)) = (keys::wheel_units(*dy), keys::wheel_units(*dx)) else {
                    return Err("scroll distance exceeds the Windows wheel range".into());
                };
                // i16::MIN has no positive twin: refused like any distance out of range.
                let right = left
                    .checked_neg()
                    .ok_or("scroll distance exceeds the Windows wheel range")?;
                for (msg, delta) in [(WM_MOUSEWHEEL, up), (WM_MOUSEHWHEEL, right)] {
                    if delta != 0 {
                        out.push(Msg::Wheel { msg, x, y, delta });
                    }
                }
            }
            PlannedEvent::KeyDown { key } | PlannedEvent::KeyUp { key } => {
                if MODIFIER_NAMES.contains(&key.to_ascii_lowercase().as_str()) {
                    return Err("bad_command: shortcuts with modifiers need drive mode on Windows".into());
                }
                let vk = match keys::virtual_key(key)? {
                    Vk::Code(vk) => vk,
                    Vk::NeedsLayout(c) => {
                        // A punctuation key in background: its character, typed.
                        if matches!(e, PlannedEvent::KeyDown { .. }) {
                            out.extend(
                                keys::utf16_units(&c.to_string())
                                    .into_iter()
                                    .map(|unit| Msg::Char { unit }),
                            );
                        }
                        continue;
                    }
                };
                let msg = if matches!(e, PlannedEvent::KeyDown { .. }) {
                    WM_KEYDOWN
                } else {
                    WM_KEYUP
                };
                out.push(Msg::Key { msg, vk });
            }
            PlannedEvent::Unicode { text } => {
                let typed = keys::typed(text);
                let is_char = |p: &keys::Typed| matches!(p, keys::Typed::Unit(_));
                let first_char = typed.iter().position(is_char);
                let last_char = typed.iter().rposition(is_char);
                for (i, piece) in typed.into_iter().enumerate() {
                    if i > 0 && Some(i) == first_char {
                        out.push(Msg::Sleep { ms: LEADING_KEYS_MS });
                    }
                    match piece {
                        keys::Typed::Key(vk) if first_char < Some(i) && Some(i) < last_char => {
                            out.push(Msg::TypedKey { vk });
                        }
                        keys::Typed::Key(vk) => {
                            out.push(Msg::Key { msg: WM_KEYDOWN, vk });
                            out.push(Msg::Key { msg: WM_KEYUP, vk });
                        }
                        keys::Typed::Unit(unit) => out.push(Msg::Char { unit }),
                    }
                }
            }
            PlannedEvent::Sleep { ms } => out.push(Msg::Sleep { ms: *ms }),
        }
    }
    Ok(out)
}

/// How long an app gets to take the Returns and Tabs a text starts with, before
/// the first character is posted behind them. They stay ordinary keys: a key
/// from the line before can still be waiting, and its character has to come first.
const LEADING_KEYS_MS: u64 = 50;

/// The messages (msg, wParam, lParam) of a Return or Tab inside a text.
/// An app makes the character of a posted key only when it takes the key, and
/// that character goes behind everything already posted: "a\nb" arrived as
/// "ab\n". So the character is posted here, in its place, and the key carries
/// the "released" bit, which keeps the app from making a second one.
pub fn typed_key(vk: u16, scan: u32) -> [(u32, usize, isize); 3] {
    let down = key_lparam(WM_KEYDOWN, scan, false);
    [
        (WM_KEYDOWN, vk as usize, down | i32::MIN as isize),
        // Return and Tab have the code of their character.
        (WM_CHAR, vk as usize, down),
        (WM_KEYUP, vk as usize, key_lparam(WM_KEYUP, scan, false)),
    ]
}

/// Firefox and Thunderbird act on a Return by themselves when its character is
/// not the next message, and then act again when the character comes: one Return
/// pressed two buttons.
pub fn acts_on_the_key(class: &str) -> bool {
    class.starts_with("Mozilla")
}

/// The messages (msg, wParam, lParam) of a key that goes down in such a window,
/// or None for a key without a character. An app makes the character of a posted
/// key when it takes the key, behind everything already waiting, the release
/// too. The "released" bit keeps it from making one. Return, Tab, Backspace and
/// Escape work without it. Sent as a second message it could still come late.
/// Space, letters and digits do nothing until their character comes.
pub fn key_down_once(vk: u16, scan: u32) -> Option<Vec<(u32, usize, isize)>> {
    let unit = match vk {
        0x08 | keys::VK_TAB | keys::VK_RETURN | 0x1B => None,
        // Space and digits have the code of their character.
        0x20 | 0x30..=0x39 => Some(vk),
        0x41..=0x5A => Some(vk + 0x20),
        _ => return None,
    };
    let down = key_lparam(WM_KEYDOWN, scan, false);
    let mut out = vec![(WM_KEYDOWN, vk as usize, down | i32::MIN as isize)];
    out.extend(unit.map(|u| (WM_CHAR, u as usize, down)));
    Some(out)
}

/// lParam of a WM_KEYDOWN or WM_KEYUP: repeat count 1, the scan code, and
/// for key up the previous-state and transition bits.
pub fn key_lparam(msg: u32, scan: u32, extended: bool) -> isize {
    let mut l = 1u32 | ((scan & 0xFF) << 16);
    if extended {
        l |= 1 << 24;
    }
    if msg == WM_KEYUP {
        l |= (1 << 30) | (1 << 31);
    }
    l as i32 as isize
}

/// lParam with a point: x in the low word, y in the high word, both signed.
pub fn point_lparam(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | (x as u16 as u32)) as i32 as isize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firefox_gets_no_character_it_could_act_on_a_second_time() {
        assert!(acts_on_the_key("MozillaWindowClass"));
        assert!(!acts_on_the_key("Chrome_RenderWidgetHostHWND"));
        // Bit 31, "released": TranslateMessage makes no character.
        let key = (WM_KEYDOWN, 0x0D, 0x801C_0001_u32 as i32 as isize);
        assert_eq!(key_down_once(keys::VK_RETURN, 0x1C), Some(vec![key]));
        for key in ["tab", "delete", "esc"] {
            let Ok(Vk::Code(vk)) = keys::virtual_key(key) else {
                panic!("{key}")
            };
            assert_eq!(key_down_once(vk, 1).unwrap().len(), 1, "{key}");
        }
        for (key, unit) in [("a", 'a'), ("7", '7'), ("space", ' ')] {
            let Ok(Vk::Code(vk)) = keys::virtual_key(key) else {
                panic!("{key}")
            };
            let got = key_down_once(vk, 1).unwrap();
            assert_eq!(got[1..], [(WM_CHAR, unit as usize, 0x0001_0001)], "{key}");
        }
        for key in ["down", "f5", "home", "forwarddelete"] {
            let Ok(Vk::Code(vk)) = keys::virtual_key(key) else {
                panic!("{key}")
            };
            assert_eq!(key_down_once(vk, 1), None, "{key}");
        }
    }

    #[test]
    fn a_click_is_down_and_up_at_the_planned_point() {
        let ev = [
            PlannedEvent::MouseMove { x: 120.5, y: 40.5 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        assert_eq!(
            messages(&ev).unwrap(),
            vec![
                Msg::Mouse {
                    msg: WM_LBUTTONDOWN,
                    x: 120.5,
                    y: 40.5,
                    wparam: MK_LBUTTON
                },
                Msg::Mouse {
                    msg: WM_LBUTTONUP,
                    x: 120.5,
                    y: 40.5,
                    wparam: 0
                },
            ]
        );
        assert!(
            messages(&[PlannedEvent::MouseDown { button: Button::Left }]).is_err(),
            "no point"
        );
    }

    #[test]
    fn text_is_chars_and_named_keys_are_key_messages() {
        let ev = [
            PlannedEvent::Unicode { text: "é😀".into() },
            PlannedEvent::KeyDown { key: "return".into() },
            PlannedEvent::KeyUp { key: "return".into() },
            PlannedEvent::KeyDown { key: ";".into() },
            PlannedEvent::KeyUp { key: ";".into() },
        ];
        let m = messages(&ev).unwrap();
        assert_eq!(m.len(), 3 + 2 + 1);
        assert_eq!(
            m[3],
            Msg::Key {
                msg: WM_KEYDOWN,
                vk: 0x0D
            }
        );
        assert_eq!(m[5], Msg::Char { unit: ';' as u16 });
    }

    #[test]
    fn modifier_shortcuts_are_refused_in_background() {
        let ev = [
            PlannedEvent::KeyDown { key: "control".into() },
            PlannedEvent::KeyDown { key: "s".into() },
        ];
        assert!(messages(&ev).unwrap_err().contains("drive mode"));
    }

    #[test]
    fn a_drag_is_refused_before_anything_is_posted() {
        // `drag x1 y1 x2 y2` plans move, down, move, up. Posted, the down
        // and up would land in the windows under two different points.
        for button in [Button::Left, Button::Right, Button::Middle] {
            let drag = [
                PlannedEvent::MouseMove { x: 10.0, y: 10.0 },
                PlannedEvent::MouseDown { button },
                PlannedEvent::MouseMove { x: 300.0, y: 200.0 },
                PlannedEvent::MouseUp { button },
            ];
            assert_eq!(messages(&drag).unwrap_err(), NO_DRAG);
            // A move while held is refused even without the release.
            assert_eq!(messages(&drag[..3]).unwrap_err(), NO_DRAG);
            // Drive mode still sends the drag.
            assert!(keys::records(&drag, [0, 0, 1920, 1080]).is_ok());
        }
    }

    /// Lines as the brain sends them, each planned alone.
    fn line(l: &str) -> Result<Vec<Msg>, String> {
        use freefall_client_core::{lines, plan};
        let map = plan::Mapping {
            region: [0.0, 0.0, 800.0, 600.0],
            frame: [800, 600],
        };
        messages(&plan::plan(&lines::parse(l).unwrap(), &map).unwrap())
    }

    #[test]
    fn a_drag_and_a_held_button_are_refused_under_their_own_code() {
        for l in ["drag 10 10 300 200", "hold mouse left", "hold mouse right"] {
            let refused = line(l).unwrap_err();
            assert!(refused.starts_with("background_drag:"), "{l}: {refused}");
        }
        // Clicks, scrolls and lone moves are as before.
        assert_eq!(line("move 5 5").unwrap(), []);
        assert_eq!(line("click 10 20").unwrap().len(), 2);
        assert_eq!(line("double 10 20").unwrap().len(), 4);
        assert_eq!(line("scroll 10 20 0 120").unwrap().len(), 1);
    }

    #[test]
    fn moves_with_no_button_held_still_work() {
        let at = |x: f64| PlannedEvent::MouseMove { x, y: 5.0 };
        let click = |button| (PlannedEvent::MouseDown { button }, PlannedEvent::MouseUp { button });
        let (ld, lu) = click(Button::Left);
        let (rd, ru) = click(Button::Right);
        // A standalone move posts nothing.
        assert_eq!(messages(&[at(1.0)]).unwrap(), vec![]);
        // Moves before a click: the click is at the last point.
        let m = messages(&[at(1.0), at(2.0), ld.clone(), lu.clone()]).unwrap();
        assert_eq!(m.len(), 2);
        assert!(m.iter().all(|m| matches!(m, Msg::Mouse { x, .. } if *x == 2.0)));
        // A double click, a right click, then a move after the buttons are up.
        let m = messages(&[at(3.0), ld.clone(), lu.clone(), ld, lu, at(4.0), rd, ru, at(5.0)]).unwrap();
        let kinds: Vec<u32> = m
            .iter()
            .map(|m| match m {
                Msg::Mouse { msg, .. } => *msg,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_RBUTTONDOWN,
                WM_RBUTTONUP
            ]
        );
    }

    #[test]
    fn wheel_deltas_match_drive_mode() {
        let ev = [
            PlannedEvent::MouseMove { x: 1.0, y: 2.0 },
            PlannedEvent::Scroll { dx: -1, dy: -2 },
        ];
        // Lines, positive up and left: 2 lines down, 1 line right.
        assert_eq!(
            messages(&ev).unwrap(),
            vec![
                Msg::Wheel {
                    msg: WM_MOUSEWHEEL,
                    x: 1.0,
                    y: 2.0,
                    delta: -80
                },
                Msg::Wheel {
                    msg: WM_MOUSEHWHEEL,
                    x: 1.0,
                    y: 2.0,
                    delta: 40
                },
            ]
        );
        // The same numbers drive mode sends through SendInput.
        let drive = keys::records(&ev, [0, 0, 100, 100]).unwrap();
        assert_eq!(
            drive[1],
            keys::Record::Mouse {
                dx: 0,
                dy: 0,
                data: -80,
                flags: keys::MOUSEEVENTF_WHEEL
            }
        );
        assert_eq!(
            drive[2],
            keys::Record::Mouse {
                dx: 0,
                dy: 0,
                data: 40,
                flags: keys::MOUSEEVENTF_HWHEEL
            }
        );
    }

    #[test]
    fn lparams_pack_like_win32() {
        assert_eq!(point_lparam(10, 20), 0x0014_000A);
        assert_eq!(point_lparam(-1, 0), 0x0000_FFFF);
        assert_eq!(key_lparam(WM_KEYDOWN, 0x1C, false), 0x001C_0001);
        assert_eq!(key_lparam(WM_KEYUP, 0x1C, false) as u32, 0xC01C_0001);
    }

    #[test]
    fn unicode_newlines_and_tabs_emit_key_messages() {
        let got = messages(&[PlannedEvent::Unicode {
            text: "\ta\r\n\tb\n".into(),
        }])
        .unwrap();
        let key = |msg, vk| Msg::Key { msg, vk };
        assert_eq!(
            got,
            vec![
                // The app may still have the line before: an ordinary key, and time to take it.
                key(WM_KEYDOWN, keys::VK_TAB),
                key(WM_KEYUP, keys::VK_TAB),
                Msg::Sleep { ms: LEADING_KEYS_MS },
                Msg::Char { unit: b'a' as u16 },
                Msg::TypedKey { vk: keys::VK_RETURN },
                Msg::TypedKey { vk: keys::VK_TAB },
                Msg::Char { unit: b'b' as u16 },
                // Nothing is typed behind this one: an ordinary key.
                key(WM_KEYDOWN, keys::VK_RETURN),
                key(WM_KEYUP, keys::VK_RETURN),
            ]
        );
    }

    #[test]
    fn a_typed_key_brings_its_character_and_makes_no_second_one() {
        assert_eq!(
            typed_key(keys::VK_RETURN, 0x1C),
            [
                // Bit 31, "released": TranslateMessage makes no character.
                (WM_KEYDOWN, 0x0D, 0x801C_0001_u32 as i32 as isize),
                (WM_CHAR, '\r' as usize, 0x001C_0001),
                (WM_KEYUP, 0x0D, 0xC01C_0001_u32 as i32 as isize),
            ]
        );
    }
}
