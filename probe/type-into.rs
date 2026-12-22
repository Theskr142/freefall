//! Probe only: type each argument after the pid as one `type` line, with the real Windows backend in Background mode.
#[cfg(windows)]
fn main() {
    use freefall_client_core::{backend::Input, plan::PlannedEvent, privacy::TargetBinding, protocol::Mode};
    use freefall_windows::win;
    win::init().unwrap();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pid: u32 = args[0].parse().unwrap();
    let target = TargetBinding { pid, start_time: win::probe::start_time(pid).unwrap() };
    let mut input = win::input::WinInput::default();
    let start = std::time::Instant::now();
    let mut said = String::from("ok");
    for line in &args[1..] {
        let text = line.replace("\\n", "\n").replace("\\t", "\t");
        if let Err(e) = input.post(&[PlannedEvent::Unicode { text }], Mode::Background, Some(target)) {
            said = e;
            break;
        }
    }
    println!("{said} {} ms", start.elapsed().as_millis());
}
#[cfg(not(windows))]
fn main() {}
