//! Probe: dp8 PID STEP... with the real Windows backend in Background mode, one session. "@X,Y" clicks, "~500" sleeps, anything else is typed.
#[cfg(windows)]
fn main() {
    use freefall_client_core::{backend::Input, lines::Button, plan::PlannedEvent as E, privacy::TargetBinding, protocol::Mode};
    use freefall_windows::win;
    win::init().unwrap();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pid: u32 = args[0].parse().unwrap();
    let target = TargetBinding { pid, start_time: win::probe::start_time(pid).unwrap() };
    NEW
    let mut said = Vec::new();
    for step in &args[1..] {
        if let Some(ms) = step.strip_prefix('~') {
            std::thread::sleep(std::time::Duration::from_millis(ms.parse().unwrap()));
            continue;
        }
        let events = match step.strip_prefix('@') {
            Some(at) => {
                let (x, y) = at.split_once(',').unwrap();
                let button = Button::Left;
                vec![E::MouseMove { x: x.parse().unwrap(), y: y.parse().unwrap() }, E::MouseDown { button }, E::Sleep { ms: 30 }, E::MouseUp { button }]
            }
            None => vec![E::Unicode { text: step.replace("\\n", "\n") }],
        };
        let r = input.post(&events, Mode::Background, Some(target));
        said.push(r.map_or_else(|e| e, |_| "ok".into()));
    }
    println!("{}", said.join(", "));
}
#[cfg(not(windows))]
fn main() {}
