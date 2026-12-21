//! The model behind the agent under measurement: tongs' scripted server, started with a script long enough for a
//! whole benchmark run. Prints its URL on one line, then serves until stdin closes.
//!
//!     fake-model text            every turn answers with one short line
//!     fake-model work:800        every turn runs `sleep 0.8` through the agent's shell tool, then answers
//!
//! `work` is how a turn is made to take a known time without a model: the agent is busy in a child process for
//! exactly that long, which is also the case a runtime's idle detection gets wrong.

use std::io::Read;

use tongs_fake::{Answer, FakeServer, Profile, Reply, ToolCallReply};

const TURNS: usize = 2000;

fn script(kind: &str) -> Result<Vec<Reply>, String> {
    let mut out = Vec::with_capacity(TURNS * 2);
    if kind == "text" {
        for n in 0..TURNS {
            out.push(Reply::text(format!("ok {n}")));
        }
        return Ok(out);
    }
    if let Some(ms) = kind.strip_prefix("work:") {
        let ms: u64 = ms
            .parse()
            .map_err(|_| format!("work:<ms> wants a number, got {ms:?}"))?;
        let secs = format!("{}.{:03}", ms / 1000, ms % 1000);
        for n in 0..TURNS {
            let args = format!("{{\"command\":\"sleep {secs}\"}}");
            out.push(Reply::Answer(
                Answer::text("").with_call(ToolCallReply::new(format!("c{n}"), "shell", args)),
            ));
            out.push(Reply::text(format!("done {n}")));
        }
        return Ok(out);
    }
    Err(format!("unknown script {kind:?}: text | work:<ms>"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let kind = std::env::args().nth(1).unwrap_or_else(|| "text".to_owned());
    let replies = match script(&kind) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("fake-model: {e}");
            std::process::exit(64);
        }
    };
    let server = match FakeServer::builder(Profile::Slot)
        .replies(replies)
        .start()
        .await
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("fake-model: {e}");
            std::process::exit(1);
        }
    };
    println!("{}", server.url());
    // Whoever started this holds stdin; when they go, so does the server.
    let _ = tokio::task::spawn_blocking(|| {
        let mut sink = [0u8; 64];
        let mut stdin = std::io::stdin();
        while matches!(stdin.read(&mut sink), Ok(n) if n > 0) {}
    })
    .await;
}
