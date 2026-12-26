//! Line protocol on /run/ammonite-splash.sock + handoff state machine.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command { Ping, Info, Status(String), Progress(u8), Deactivate, DeactivateLater, Quit }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State { Running, Deactivated, Quitting }

impl State {
    pub fn as_str(self) -> &'static str {
        match self { State::Running => "running", State::Deactivated => "deactivated", State::Quitting => "quitting" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect { None, Redraw, Deactivate, DeactivateLater, Quit }

pub fn parse_command(line: &str) -> Result<Command, String> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (cmd, arg) = match line.split_once(' ') { Some((c, a)) => (c, a), None => (line, "") };
    match cmd {
        "ping" => Ok(Command::Ping),
        "info" => Ok(Command::Info),
        "status" => Ok(Command::Status(arg.chars().filter(|c| !c.is_control()).take(256).collect())),
        "progress" => arg.trim().parse::<f32>().ok().filter(|v| v.is_finite())
            .map(|v| Command::Progress(v.clamp(0.0, 100.0).round() as u8))
            .ok_or_else(|| format!("bad progress {arg:?}")),
        "deactivate" => Ok(Command::Deactivate),
        "deactivate-later" => Ok(Command::DeactivateLater),
        "quit" => Ok(Command::Quit),
        "" => Err("empty command".into()),
        other => Err(format!("unknown command {other:?}")),
    }
}

#[derive(Debug)]
pub struct Controller { pub state: State, pub status: String, pub progress: Option<u8> }

impl Default for Controller {
    fn default() -> Self { Controller { state: State::Running, status: String::new(), progress: None } }
}

impl Controller {
    pub fn handle(&mut self, cmd: Command) -> (String, Effect) {
        if self.state == State::Quitting { return ("err quitting".into(), Effect::None); }
        match cmd {
            Command::Ping => (format!("ok {}", self.state.as_str()), Effect::None),
            Command::Info => (format!("ok state={} progress={} status={}", self.state.as_str(),
                self.progress.map(|p| p.to_string()).unwrap_or_else(|| "-".into()), self.status), Effect::None),
            Command::Status(s) => { self.status = s; ("ok".into(), Effect::None) }
            Command::Progress(p) => {
                self.progress = Some(p);
                ("ok".into(), if self.state == State::Running { Effect::Redraw } else { Effect::None })
            }
            Command::Deactivate => {
                if self.state == State::Deactivated { return ("ok deactivated".into(), Effect::None); }
                self.state = State::Deactivated;
                ("ok deactivated".into(), Effect::Deactivate)
            }
            Command::DeactivateLater => {
                if self.state == State::Deactivated { return ("ok deactivated".into(), Effect::None); }
                ("ok waiting for compositor".into(), Effect::DeactivateLater)
            }
            Command::Quit => { self.state = State::Quitting; ("ok quitting".into(), Effect::Quit) }
        }
    }
}

/// Send one command and return the reply line.
pub fn request(socket: &Path, line: &str, timeout: Duration) -> Result<String, String> {
    let mut s = UnixStream::connect(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    s.set_read_timeout(Some(timeout)).ok();
    s.set_write_timeout(Some(timeout)).ok();
    s.write_all(format!("{}\n", line.trim_end()).as_bytes()).map_err(|e| e.to_string())?;
    let mut r = String::new();
    BufReader::new(s).read_line(&mut r).map_err(|e| e.to_string())?;
    if r.is_empty() { return Err("no reply".into()); }
    Ok(r.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse() {
        assert_eq!(parse_command("ping\n").unwrap(), Command::Ping);
        assert_eq!(parse_command("status Mounting /home").unwrap(), Command::Status("Mounting /home".into()));
        assert_eq!(parse_command("progress 42").unwrap(), Command::Progress(42));
        assert_eq!(parse_command("progress 250").unwrap(), Command::Progress(100));
        assert!(parse_command("progress x").is_err());
        assert!(parse_command("explode").is_err());
        assert!(parse_command("").is_err());
    }
    #[test]
    fn state_machine() {
        let mut c = Controller::default();
        assert_eq!(c.handle(Command::Ping).0, "ok running");
        assert_eq!(c.handle(Command::Progress(10)).1, Effect::Redraw);
        assert_eq!(c.handle(Command::Deactivate), ("ok deactivated".into(), Effect::Deactivate));
        assert_eq!(c.handle(Command::Deactivate), ("ok deactivated".into(), Effect::None));
        assert_eq!(c.handle(Command::Progress(20)).1, Effect::None);
        assert_eq!(c.handle(Command::Ping).0, "ok deactivated");
        assert_eq!(c.handle(Command::Quit), ("ok quitting".into(), Effect::Quit));
        assert_eq!(c.handle(Command::Ping).0, "err quitting");
    }
}
