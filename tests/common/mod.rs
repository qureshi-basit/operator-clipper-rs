//! Helpers shared by the integration tests. Each test binary uses a different subset.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg").arg("-version").output().is_ok()
}

pub fn clipper(args: &[&str], path: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clipper"));
    cmd.args(args);
    if let Some(p) = path {
        cmd.env("PATH", p);
    }
    cmd.output().expect("run clipper")
}

pub fn stdout_ok(o: Output) -> String {
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "clipper failed: {err}");
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

/// 40 s, 320x180 test pattern. The tone is loud at 20-25 s, medium at 5-10 s, quiet otherwise.
pub fn make_video(dir: &Path) -> PathBuf {
    let video = dir.join("vod.mp4");
    let vol = "volume='if(between(t,20,25),1,if(between(t,5,10),0.3,0.003))':eval=frame";
    let o = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x180:rate=10:duration=40",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=40"])
        .args(["-af", vol, "-c:v", "libx264", "-c:a", "aac", "-shortest"])
        .arg(&video)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    video
}
