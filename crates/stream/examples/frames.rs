//! Extract evenly spaced frames from an MP4 and write them as a GIF (and the first as PNG):
//!
//! ```text
//! cargo run -p phoneloop-stream --example frames -- <in.mp4> <out.gif> [count] [max_side]
//! ```

use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: frames <in.mp4> <out.gif> [count=10] [max_side=360]");
        std::process::exit(2);
    }
    let input = std::path::Path::new(&args[0]);
    let output = std::path::Path::new(&args[1]);
    let count: u64 = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(10).max(1);
    let max_side: u32 = args.get(3).map(|s| s.parse()).transpose()?.unwrap_or(360);

    let (duration_us, w, h, n) = phoneloop_stream::probe_mp4(input)?;
    println!("{}: {w}x{h}, {n} frames, {:.2} s", input.display(), duration_us as f64 / 1e6);
    let step = duration_us / 1000 / count;
    let times: Vec<u64> = (0..count).map(|i| i * step).collect();

    let t = Instant::now();
    let frames = phoneloop_stream::extract_frames(input, &times, max_side)?;
    println!(
        "decoded {} frames ({}x{}) in {} ms",
        frames.len(),
        frames[0].width(),
        frames[0].height(),
        t.elapsed().as_millis()
    );
    let t = Instant::now();
    phoneloop_stream::write_gif(&frames, (step.min(1000)) as u16, output)?;
    println!("wrote {} in {} ms", output.display(), t.elapsed().as_millis());
    Ok(())
}
