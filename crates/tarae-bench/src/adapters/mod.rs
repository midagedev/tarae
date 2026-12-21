//! One adapter per runtime. Each keeps everything it creates under its own folder inside the harness's work
//! folder, and signals only processes it started or can tie to that folder by path.

use std::path::Path;

use crate::runtime::Runtime;

mod abduco;
mod dtach;
mod hc;
mod shpool;
mod tarae;
mod tmux;
mod zellij;

pub const ALL: &[&str] = &[
    "tarae",
    "hc",
    "tmux",
    "zellij",
    "zellij+client",
    "shpool",
    "abduco",
    "dtach",
];

/// `work` is the harness's own folder; `token` is unique to this run and goes into every session name, so a
/// process list can be searched for ours without ever matching the owner's.
pub fn make(name: &str, work: &Path, token: &str) -> Option<Box<dyn Runtime>> {
    Some(match name {
        "hc" => Box::new(hc::Hc::new(work.join("hc"))),
        "tmux" => Box::new(tmux::Tmux::new(work.join("tmux"), token)),
        "zellij" => Box::new(zellij::Zellij::new(work.join("zj"), token, false)),
        "zellij+client" => Box::new(zellij::Zellij::new(work.join("zj"), token, true)),
        "shpool" => Box::new(shpool::Shpool::new(work.join("sp"), token)),
        "abduco" => Box::new(abduco::Abduco::new(work.join("ab"), token)),
        "dtach" => Box::new(dtach::Dtach::new(work.join("dt"), token)),
        "tarae" => Box::new(tarae::Tarae::new(work.join("tr"))),
        _ => return None,
    })
}

/// Unix socket names stop at about a hundred bytes on macOS; better to say so at setup than to read
/// "File name too long" from a tool halfway through a run.
pub(crate) fn check_socket_len(path: &Path) -> crate::runtime::Res<()> {
    let n = path.as_os_str().len();
    if n > 100 {
        return Err(crate::runtime::Fail::Error(format!(
            "socket path is {n} bytes ({}); pass a shorter --work",
            path.display()
        )));
    }
    Ok(())
}
