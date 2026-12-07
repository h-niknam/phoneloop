//! Inject a tap and some text:
//!
//! ```text
//! cargo run -p phoneloop-stream --example tap -- <serial> <x> <y> [text]
//! ```
//!
//! `x`/`y` are in video pixels (see the printed size); `text` is typed into the focused field.

#[path = "common/mod.rs"]
mod common;

use std::time::Duration;

use phoneloop_stream::{ControlEvent, Stream, StreamConfig, TouchAction};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: tap <serial> <x> <y> [text]");
        std::process::exit(2);
    }
    let (x, y): (u32, u32) = (args[1].parse()?, args[2].parse()?);
    let cfg = StreamConfig::new(common::adb_path(), common::server_jar(), args[0].as_str());
    let stream = Stream::start(cfg).await?;
    let info = stream.info();
    println!("video {}x{}", info.width, info.height);
    let (w, h) = (info.width, info.height);
    for action in [TouchAction::Down, TouchAction::Up] {
        stream
            .control(ControlEvent::Touch { action, x, y, frame_w: w, frame_h: h })
            .await?;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    println!("tapped {x},{y}");
    if let Some(text) = args.get(3) {
        tokio::time::sleep(Duration::from_millis(300)).await;
        stream.control(ControlEvent::Text(text.clone())).await?;
        println!("typed {text:?}");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    stream.stop().await;
    Ok(())
}
