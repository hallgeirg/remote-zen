//! Unlocking the SSH user's own locked graphical sessions (systemd-logind)
//! before a desktop connection: GNOME won't share a locked screen.

/// Run on the remote host over SSH; see the comment at its top.
pub const SCRIPT: &str = include_str!("unlock.sh");

/// Reads what `SCRIPT` printed and how it exited. `Ok(n)` is the number of
/// sessions unlocked (wait for the lock screen to go only when it's above 0);
/// `Err` says, for the person, why the screen is still locked.
pub fn outcome(status: u32, out: &str) -> Result<u32, String> {
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.contains(&"no-loginctl") {
        return Err("The host has no loginctl, so its screen can't be unlocked over SSH.".into());
    }
    let summary = lines.iter().find_map(|l| {
        let w: Vec<&str> = l.split_whitespace().collect();
        match w.as_slice() {
            ["unlocked", n, "failed", m, "others", o] => Some((n.parse::<u32>().ok()?, m.parse::<u32>().ok()?, o.parse::<u32>().ok()?)),
            _ => None,
        }
    });
    let details = lines.iter().filter(|l| !l.starts_with("unlocked ")).copied().collect::<Vec<_>>().join("; ");
    match summary {
        Some((_, failed, _)) if failed > 0 || status != 0 => {
            let why = if details.is_empty() { format!("exit {status}") } else { details };
            Err(format!("The screen is still locked: loginctl refused to unlock it ({why})."))
        }
        Some((0, 0, others)) if others > 0 => {
            Err("The screen is locked by another user's session. Unlock it with that user's SSH login.".into())
        }
        Some((unlocked, _, _)) => Ok(unlocked),
        None => Err(format!("The unlock script failed (exit {status}): {}", if details.is_empty() { "no output" } else { &details })),
    }
}

#[cfg(test)]
#[path = "unlock_tests.rs"]
mod tests;
