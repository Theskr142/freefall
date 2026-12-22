//! Probe: dp7 PID STEP... with the real Windows backend in Background mode. "!return" presses a key, "~500" sleeps, "@30,40" clicks there, anything else is typed.
#[cfg(windows)]
fn main() {
    use freefall_client_core::{backend::Input, plan::PlannedEvent as E, privacy::TargetBinding, protocol::Mode};
    use freefall_windows::win;
    win::init().unwrap();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pid: u32 = args[0].parse().unwrap();
    let target = TargetBinding { pid, start_time: win::probe::start_time(pid).unwrap() };
    let mut input = win::input::WinInput::default();
    let mut said = Vec::new();
    for step in &args[1..] {
        if let Some(ms) = step.strip_prefix('~') {
            std::thread::sleep(std::time::Duration::from_millis(ms.parse().unwrap()));
            continue;
        }
        let events = match step.strip_prefix('!') {
            None if step.starts_with('@') => {
                let (x, y) = step[1..].split_once(',').unwrap();
                let button = freefall_client_core::lines::Button::Left;
                let at = E::MouseMove { x: x.parse().unwrap(), y: y.parse().unwrap() };
                vec![at, E::MouseDown { button }, E::MouseUp { button }]
            }
            Some(key) => vec![E::KeyDown { key: key.into() }, E::KeyUp { key: key.into() }],
            None => vec![E::Unicode { text: step.replace("\\n", "\n").replace("\\t", "\t") }],
        };
        let start = std::time::Instant::now();
        let r = input.post(&events, Mode::Background, Some(target));
        said.push(format!("{} {} ms", r.map_or_else(|e| e, |_| "ok".into()), start.elapsed().as_millis()));
    }
    println!("{}", said.join(", "));
}
#[cfg(not(windows))]
fn main() {}
