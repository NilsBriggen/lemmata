//! Drives a real relay with this crate, one step per run, for hand-testing a relay or a client
//! change against the live protocol (the unit tests only talk to a stand-in).
//!
//! ```text
//! cargo run -p lemmata-relay --example live_smoke -- create  http://127.0.0.1:8080 a.pdf state.json [password]
//! cargo run -p lemmata-relay --example live_smoke -- update  state.json b.pdf
//! cargo run -p lemmata-relay --example live_smoke -- comments state.json
//! cargo run -p lemmata-relay --example live_smoke -- revoke  state.json
//! ```
//!
//! `state.json` is a [`ShareRecord`], so it holds the key and the owner token: treat it as a secret.
//! Reviewer comments can come from the relay's own `scripts/share_client.py` / browser viewer.

use lemmata_relay::workflow;
use lemmata_relay::{Client, Expiry, ShareRecord};
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    if let Err(e) = rt.block_on(run(&args)) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn load(path: &str) -> Result<ShareRecord, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))
}

fn save(path: &str, record: &ShareRecord) -> Result<(), String> {
    let text = serde_json::to_string_pretty(record).map_err(|e| e.to_string())?;
    std::fs::write(Path::new(path), text).map_err(|e| format!("{path}: {e}"))
}

async fn run(args: &[String]) -> Result<(), String> {
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or("missing argument");
    match arg(0)? {
        "crash" => {
            // A report file as Lemmata writes it, sent the way the app sends it.
            let text = std::fs::read_to_string(arg(2)?).map_err(|e| e.to_string())?;
            let payload = lemmata_relay::CrashPayload::from_report_text(
                &text,
                "x86_64-unknown-linux-gnu",
                None,
                str::to_owned,
            )
            .ok_or("not a crash report")?;
            let id = Client::new(arg(1)?)
                .map_err(|e| e.to_string())?
                .post_crash(&payload.to_json())
                .await
                .map_err(|e| e.to_string())?;
            println!("crash accepted, id {id}");
        }
        "create" => {
            let (url, pdf, state) = (
                arg(1)?,
                std::fs::read(arg(2)?).map_err(|e| e.to_string())?,
                arg(3)?,
            );
            let password = args.get(4).map(String::as_str);
            let new = workflow::encrypt_new(&pdf, password, Expiry::Fortnight)
                .map_err(|e| e.to_string())?;
            let client = Client::new(url).map_err(|e| e.to_string())?;
            let record = workflow::upload_new(&client, url, new, Expiry::Fortnight)
                .await
                .map_err(|e| e.to_string())?;
            save(state, &record)?;
            println!("link: {}", record.link().map_err(|e| e.to_string())?);
            println!(
                "revision {} expires_at {}",
                record.revision, record.expires_at
            );
        }
        "update" => {
            let (state, pdf) = (arg(1)?, std::fs::read(arg(2)?).map_err(|e| e.to_string())?);
            let record = load(state)?;
            let client = Client::new(&record.relay_url).map_err(|e| e.to_string())?;
            let upload = workflow::encrypt_update(&record, &pdf).map_err(|e| e.to_string())?;
            let next = workflow::upload_update(&client, &record, upload)
                .await
                .map_err(|e| e.to_string())?;
            save(state, &next)?;
            println!("link: {}", next.link().map_err(|e| e.to_string())?);
            println!("revision {} expires_at {}", next.revision, next.expires_at);
        }
        "comments" => {
            let state = arg(1)?;
            let record = load(state)?;
            let client = Client::new(&record.relay_url).map_err(|e| e.to_string())?;
            let pulled = workflow::pull_comments(&client, &record)
                .await
                .map_err(|e| e.to_string())?;
            println!(
                "{} new, {} rejected, cursor {:?}",
                pulled.fresh.len(),
                pulled.rejected,
                pulled.cursor
            );
            for c in &pulled.fresh {
                println!(
                    "- {} (rev {}, p.{} at {:.3},{:.3}, {} ms): {}",
                    c.author, c.revision, c.page, c.x, c.y, c.created_ms, c.body
                );
            }
            save(state, &workflow::after_import(&record, &pulled))?;
        }
        "revoke" => {
            let record = load(arg(1)?)?;
            Client::new(&record.relay_url)
                .map_err(|e| e.to_string())?
                .delete_share(&record.share_id, &record.owner_token)
                .await
                .map_err(|e| e.to_string())?;
            println!("revoked {}", record.share_id);
        }
        other => return Err(format!("unknown step {other:?}")),
    }
    Ok(())
}
