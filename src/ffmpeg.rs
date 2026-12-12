use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Cutting mode controlling how FFmpeg handles non-keyframe In-points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutMode {
    /// Snap In-point backward to the nearest preceding keyframe; 100% stream copy.
    KeyframeSnap = 0,
    /// Re-encode only the short lead-in GOP (In -> next keyframe) with matching
    /// codec parameters, then stream-copy the rest and concatenate losslessly.
    SmartCut = 1,
    /// Pass the exact timestamp directly to `-c copy` without snapping or re-encoding.
    ExactCopy = 2,
}

impl CutMode {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => CutMode::SmartCut,
            2 => CutMode::ExactCopy,
            _ => CutMode::KeyframeSnap,
        }
    }
}

/// Located FFmpeg & FFprobe executable paths.
#[derive(Clone, Debug)]
pub struct FfmpegPaths {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub is_bundled: bool,
}

/// Metadata probed from the loaded video file.
#[derive(Clone, Debug)]
pub struct VideoInfo {
    pub path: PathBuf,
    pub filename: String,
    pub duration_sec: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub video_codec_raw: String,
    pub video_codec: String,
    pub audio_codec: String,
    pub has_audio: bool,
    pub profile: Option<String>,
    pub level: Option<i32>,
    pub pix_fmt: Option<String>,
    pub timescale: Option<u32>,
    pub color_space: Option<String>,
    pub color_transfer: Option<String>,
    pub color_primaries: Option<String>,
    pub file_size_bytes: u64,
    pub keyframes: Vec<f64>,
}

/// Decoded RGB24 frame buffer ready for Slint `SharedPixelBuffer`.
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub rgb_bytes: Vec<u8>,
}

fn hidden_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Locate `ffmpeg` and `ffprobe`, preferring portable binaries placed next to the app `.exe`.
pub fn locate_ffmpeg() -> Result<FfmpegPaths, String> {
    let exe_name_ffmpeg = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let exe_name_ffprobe = if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" };

    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(exe_dir) = current_exe.parent() {
            let candidates = [
                (
                    exe_dir.join("bin").join(exe_name_ffmpeg),
                    exe_dir.join("bin").join(exe_name_ffprobe),
                ),
                (exe_dir.join(exe_name_ffmpeg), exe_dir.join(exe_name_ffprobe)),
            ];
            for (ff, fp) in candidates {
                if ff.is_file() && fp.is_file() {
                    return Ok(FfmpegPaths {
                        ffmpeg: ff,
                        ffprobe: fp,
                        is_bundled: true,
                    });
                }
            }
        }
    }

    // Fallback to system PATH
    let ff_path = PathBuf::from(exe_name_ffmpeg);
    let fp_path = PathBuf::from(exe_name_ffprobe);

    let ff_ok = hidden_command(&ff_path)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    let fp_ok = hidden_command(&fp_path)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if ff_ok && fp_ok {
        Ok(FfmpegPaths {
            ffmpeg: ff_path,
            ffprobe: fp_path,
            is_bundled: false,
        })
    } else {
        Err(
            "FFmpeg / FFprobe not found. Place ffmpeg.exe and ffprobe.exe in the app folder (or bin/ subfolder) or add them to PATH."
                .to_string(),
        )
    }
}

#[derive(Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    profile: Option<String>,
    level: Option<i32>,
    pix_fmt: Option<String>,
    time_base: Option<String>,
    color_space: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    r_frame_rate: Option<String>,
    avg_frame_rate: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    size: Option<String>,
}

fn parse_fps(raw: Option<&str>) -> Option<f64> {
    let s = raw?.trim();
    if let Some((num, den)) = s.split_once('/') {
        let n: f64 = num.parse().ok()?;
        let d: f64 = den.parse().ok()?;
        if d > 0.0 && n > 0.0 {
            let fps = n / d;
            if fps.is_finite() && fps > 0.1 && fps < 1000.0 {
                return Some(fps);
            }
        }
    } else if let Ok(v) = s.parse::<f64>() {
        if v.is_finite() && v > 0.1 && v < 1000.0 {
            return Some(v);
        }
    }
    None
}

fn parse_timescale(time_base: Option<&str>) -> Option<u32> {
    let s = time_base?.trim();
    let (num, den) = s.split_once('/')?;
    if num == "1" {
        let d: u32 = den.parse().ok()?;
        if d > 0 {
            return Some(d);
        }
    }
    None
}

fn clean_opt_str(val: Option<&String>) -> Option<String> {
    let s = val?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(s.to_string())
    }
}

/// Probe video metadata, codec parameters, and keyframe timestamps via `ffprobe`.
pub fn probe_video(paths: &FfmpegPaths, video_path: &Path) -> Result<VideoInfo, String> {
    let meta_out = hidden_command(&paths.ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| format!("Failed to run ffprobe: {e}"))?;

    if !meta_out.status.success() {
        let err = String::from_utf8_lossy(&meta_out.stderr);
        return Err(format!("ffprobe error: {}", err.trim()));
    }

    let parsed: FfprobeOutput = serde_json::from_slice(&meta_out.stdout)
        .map_err(|e| format!("Failed to parse ffprobe metadata: {e}"))?;

    let video_stream = parsed
        .streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("video"))
        .ok_or_else(|| "No video stream found in this file.".to_string())?;

    let audio_stream = parsed
        .streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("audio"));

    let duration_sec = parsed
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
        .ok_or_else(|| "Could not determine video duration.".to_string())?;

    let file_size_bytes = parsed
        .format
        .as_ref()
        .and_then(|f| f.size.as_deref())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| std::fs::metadata(video_path).ok().map(|m| m.len()))
        .unwrap_or(0);

    let width = video_stream.width.unwrap_or(1280);
    let height = video_stream.height.unwrap_or(720);
    let fps = parse_fps(video_stream.avg_frame_rate.as_deref())
        .or_else(|| parse_fps(video_stream.r_frame_rate.as_deref()))
        .unwrap_or(30.0);

    let video_codec_raw = video_stream
        .codec_name
        .clone()
        .unwrap_or_else(|| "unknown".to_string())
        .to_ascii_lowercase();
    let video_codec = video_codec_raw.to_uppercase();
    let has_audio = audio_stream.is_some();
    let audio_codec = audio_stream
        .and_then(|a| a.codec_name.clone())
        .unwrap_or_else(|| "none".to_string())
        .to_uppercase();

    let keyframes = probe_keyframes(paths, video_path);

    let filename = video_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| video_path.to_string_lossy().to_string());

    Ok(VideoInfo {
        path: video_path.to_path_buf(),
        filename,
        duration_sec,
        width,
        height,
        fps,
        video_codec_raw,
        video_codec,
        audio_codec,
        has_audio,
        profile: clean_opt_str(video_stream.profile.as_ref()),
        level: video_stream.level.filter(|&l| l > 0),
        pix_fmt: clean_opt_str(video_stream.pix_fmt.as_ref()),
        timescale: parse_timescale(video_stream.time_base.as_deref()),
        color_space: clean_opt_str(video_stream.color_space.as_ref()),
        color_transfer: clean_opt_str(video_stream.color_transfer.as_ref()),
        color_primaries: clean_opt_str(video_stream.color_primaries.as_ref()),
        file_size_bytes,
        keyframes,
    })
}

fn probe_keyframes(paths: &FfmpegPaths, video_path: &Path) -> Vec<f64> {
    let output = hidden_command(&paths.ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time,flags",
            "-of",
            "csv=print_section=0",
        ])
        .arg(video_path)
        .output();

    let Ok(out) = output else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut kfs = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.split(',');
        let pts_str = parts.next().unwrap_or("").trim();
        let flags = parts.next().unwrap_or("").trim();
        if flags.contains('K') {
            if let Ok(ts) = pts_str.parse::<f64>() {
                if ts.is_finite() && ts >= 0.0 {
                    kfs.push(ts);
                }
            }
        }
    }
    kfs.sort_by(|a, b| a.total_cmp(b));
    kfs.dedup_by(|a, b| (*a - *b).abs() < 0.001);
    kfs
}

/// Decode a single preview frame at `timestamp_sec` directly into an RGB24 buffer in memory.
pub fn extract_preview_frame(
    paths: &FfmpegPaths,
    video_path: &Path,
    timestamp_sec: f64,
    video_width: u32,
    video_height: u32,
    max_preview_width: u32,
) -> Result<PreviewFrame, String> {
    let target_w = video_width.min(max_preview_width).max(2);
    let out_w = (target_w / 2) * 2;
    let scaled_h =
        ((video_height as f64) * (out_w as f64) / (video_width.max(1) as f64)).round() as u32;
    let out_h = (scaled_h.max(2) / 2) * 2;

    let ts = format!("{:.6}", timestamp_sec.max(0.0));
    let scale_filter = format!("scale={out_w}:{out_h}");

    let output = hidden_command(&paths.ffmpeg)
        .args(["-v", "error", "-ss", &ts, "-i"])
        .arg(video_path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &scale_filter,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .output()
        .map_err(|e| format!("Failed to extract preview frame: {e}"))?;

    let expected_len = (out_w as usize) * (out_h as usize) * 3;
    if !output.status.success() || output.stdout.len() < expected_len {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Preview decode failed: {}", err.trim()));
    }

    let mut rgb_bytes = output.stdout;
    rgb_bytes.truncate(expected_len);

    Ok(PreviewFrame {
        width: out_w,
        height: out_h,
        rgb_bytes,
    })
}

fn is_mp4_family(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v"))
        .unwrap_or(false)
}

/// Pure lossless stream-copy cut (remuxing, zero re-encoding).
pub fn lossless_cut_segment(
    paths: &FfmpegPaths,
    input_path: &Path,
    output_path: &Path,
    start_sec: f64,
    end_sec: f64,
    video_audio_only: bool,
) -> Result<(), String> {
    if end_sec <= start_sec {
        return Err("End time must be greater than start time.".to_string());
    }

    let duration = end_sec - start_sec;
    let start_arg = format!("{:.6}", start_sec.max(0.0));
    let dur_arg = format!("{:.6}", duration);

    let mut cmd = hidden_command(&paths.ffmpeg);
    cmd.args(["-y", "-v", "error", "-ss", &start_arg, "-i"])
        .arg(input_path)
        .args(["-t", &dur_arg]);

    if video_audio_only {
        cmd.args(["-map", "0:v:0", "-map", "0:a?"]);
    } else {
        cmd.args(["-map", "0"]);
    }

    cmd.args(["-c", "copy", "-avoid_negative_ts", "make_zero"]);

    if is_mp4_family(output_path) {
        cmd.args(["-movflags", "+faststart"]);
    }

    let output = cmd
        .arg(output_path)
        .output()
        .map_err(|e| format!("Failed to launch ffmpeg: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("FFmpeg remux failed: {}", err.trim()));
    }

    Ok(())
}

/// Re-encode only the short lead-in GOP slice (`start_sec` -> `end_sec`) using
/// parameters matched to the source stream so it can be concatenated losslessly.
fn reencode_smart_head(
    paths: &FfmpegPaths,
    info: &VideoInfo,
    output_path: &Path,
    start_sec: f64,
    end_sec: f64,
    prev_kf_sec: f64,
) -> Result<(), String> {
    let duration = (end_sec - start_sec).max(0.001);
    let fast_seek = prev_kf_sec.max(0.0);
    let fine_offset = (start_sec - fast_seek).max(0.0);

    let mut cmd = hidden_command(&paths.ffmpeg);
    cmd.args([
        "-y",
        "-v",
        "error",
        "-ss",
        &format!("{fast_seek:.6}"),
        "-i",
    ])
    .arg(&info.path)
    .args([
        "-ss",
        &format!("{fine_offset:.6}"),
        "-t",
        &format!("{duration:.6}"),
        "-map",
        "0:v:0",
        "-map",
        "0:a?",
    ]);

    // Match video encoder & profile/level
    match info.video_codec_raw.as_str() {
        "h264" => {
            cmd.args(["-c:v", "libx264", "-crf", "16", "-preset", "fast"]);
            if let Some(ref prof) = info.profile {
                let mapped = match prof.to_ascii_lowercase().as_str() {
                    s if s.contains("baseline") => Some("baseline"),
                    s if s.contains("high 10") => Some("high10"),
                    s if s.contains("high 4:2:2") => Some("high422"),
                    s if s.contains("high 4:4:4") => Some("high444"),
                    s if s.contains("high") => Some("high"),
                    s if s.contains("main") => Some("main"),
                    _ => None,
                };
                if let Some(p) = mapped {
                    cmd.args(["-profile:v", p]);
                }
            }
            if let Some(lvl) = info.level {
                let formatted = format!("{}.{}", lvl / 10, lvl % 10);
                cmd.args(["-level:v", &formatted]);
            }
        }
        "hevc" | "h265" => {
            cmd.args(["-c:v", "libx265", "-crf", "18", "-preset", "fast"]);
            if is_mp4_family(output_path) {
                cmd.args(["-tag:v", "hvc1"]);
            }
        }
        "vp9" => {
            cmd.args(["-c:v", "libvpx-vp9", "-crf", "18", "-b:v", "0"]);
        }
        "av1" => {
            cmd.args(["-c:v", "libsvtav1", "-crf", "22", "-preset", "6"]);
        }
        other => {
            return Err(format!(
                "Smart Cut does not support re-encoding codec '{other}'. Switch to Keyframe Snap or Exact Copy."
            ));
        }
    }

    if let Some(ref pf) = info.pix_fmt {
        cmd.args(["-pix_fmt", pf]);
    }
    if let Some(ref cs) = info.color_space {
        cmd.args(["-colorspace", cs]);
    }
    if let Some(ref trc) = info.color_transfer {
        cmd.args(["-color_trc", trc]);
    }
    if let Some(ref prim) = info.color_primaries {
        cmd.args(["-color_primaries", prim]);
    }

    // Match MP4/MOV track timescale so concat demuxer timestamps align cleanly
    if is_mp4_family(output_path) {
        if let Some(ts) = info.timescale {
            cmd.args(["-video_track_timescale", &ts.to_string()]);
        }
    }

    // Stream-copy audio untouched (audio frames are tiny ~21ms)
    if info.has_audio {
        cmd.args(["-c:a", "copy"]);
    }

    cmd.args(["-avoid_negative_ts", "make_zero"]);

    let output = cmd
        .arg(output_path)
        .output()
        .map_err(|e| format!("Failed to run Smart Cut encoder: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Smart Cut lead-in encode failed: {}", err.trim()));
    }

    Ok(())
}

/// Smart Cut: re-encode only the partial leading GOP (`start_sec` -> `next_kf`),
/// stream-copy the remaining body (`next_kf` -> `end_sec`), and concat losslessly.
/// Returns a human-readable summary of how much (if any) was re-encoded.
pub fn cut_segment_with_mode(
    paths: &FfmpegPaths,
    info: &VideoInfo,
    output_path: &Path,
    start_sec: f64,
    end_sec: f64,
    mode: CutMode,
) -> Result<String, String> {
    if end_sec <= start_sec {
        return Err("End time must be greater than start time.".to_string());
    }

    if mode != CutMode::SmartCut {
        lossless_cut_segment(paths, &info.path, output_path, start_sec, end_sec, false)?;
        return Ok("100% lossless stream copy".to_string());
    }

    // Smart Cut: check if In-point is already on a keyframe
    if crate::timecode::is_near_keyframe(&info.keyframes, start_sec) {
        lossless_cut_segment(paths, &info.path, output_path, start_sec, end_sec, false)?;
        return Ok("In-point is on a keyframe — 100% lossless stream copy".to_string());
    }

    let prev_kf = crate::timecode::snap_to_prev_keyframe(&info.keyframes, start_sec);
    let next_kf_opt = info
        .keyframes
        .iter()
        .copied()
        .find(|&kf| kf > start_sec + 0.04 && kf < end_sec - 0.05);

    let Some(next_kf) = next_kf_opt else {
        // Entire clip falls within one GOP (no internal keyframe to stream-copy from)
        reencode_smart_head(paths, info, output_path, start_sec, end_sec, prev_kf)?;
        return Ok(format!(
            "Smart Cut: single-GOP clip ({:.2}s re-encoded)",
            end_sec - start_sec
        ));
    };

    let ext = output_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4");

    let temp_dir = std::env::temp_dir().join(format!(
        "klipcut_smart_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Could not create temp directory: {e}"))?;

    let head_path = temp_dir.join(format!("smart_head.{ext}"));
    let tail_path = temp_dir.join(format!("smart_tail.{ext}"));
    let list_path = temp_dir.join("concat_list.txt");

    let res = (|| -> Result<String, String> {
        // 1. Re-encode only the short lead-in GOP
        reencode_smart_head(paths, info, &head_path, start_sec, next_kf, prev_kf)?;

        // 2. Stream-copy the remainder from next_kf to end_sec
        lossless_cut_segment(paths, &info.path, &tail_path, next_kf, end_sec, true)?;

        // 3. Concatenate losslessly
        let head_esc = head_path.to_string_lossy().replace('\'', "'\\''");
        let tail_esc = tail_path.to_string_lossy().replace('\'', "'\\''");
        let list_txt = format!("file '{head_esc}'\nfile '{tail_esc}'\n");
        std::fs::write(&list_path, list_txt)
            .map_err(|e| format!("Failed to write concat list: {e}"))?;

        let mut cmd = hidden_command(&paths.ffmpeg);
        cmd.args(["-y", "-v", "error", "-f", "concat", "-safe", "0", "-i"])
            .arg(&list_path)
            .args(["-c", "copy"]);
        if is_mp4_family(output_path) {
            cmd.args(["-movflags", "+faststart"]);
        }

        let output = cmd
            .arg(output_path)
            .output()
            .map_err(|e| format!("Failed to run ffmpeg concat: {e}"))?;

        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(format!("Smart Cut concat failed: {}", err.trim()));
        }

        let head_dur = next_kf - start_sec;
        let tail_dur = end_sec - next_kf;
        Ok(format!(
            "Smart Cut: re-encoded {head_dur:.2}s lead-in, stream-copied {tail_dur:.2}s losslessly"
        ))
    })();

    let _ = std::fs::remove_dir_all(&temp_dir);
    res
}

/// Merge multiple cut segments into one output file using the chosen CutMode + FFmpeg concat demuxer.
pub fn merge_segments_with_mode(
    paths: &FfmpegPaths,
    info: &VideoInfo,
    output_path: &Path,
    segments: &[(f64, f64)],
    mode: CutMode,
) -> Result<String, String> {
    if segments.is_empty() {
        return Err("No segments to export.".to_string());
    }
    if segments.len() == 1 {
        return cut_segment_with_mode(paths, info, output_path, segments[0].0, segments[0].1, mode);
    }

    let ext = info
        .path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4");

    let temp_dir = std::env::temp_dir().join(format!(
        "klipcut_merge_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Could not create temp directory: {e}"))?;

    let res = (|| -> Result<String, String> {
        let mut list_content = String::new();
        for (idx, &(start, end)) in segments.iter().enumerate() {
            let part_path = temp_dir.join(format!("part_{idx:03}.{ext}"));
            cut_segment_with_mode(paths, info, &part_path, start, end, mode)?;
            let escaped = part_path.to_string_lossy().replace('\'', "'\\''");
            list_content.push_str(&format!("file '{escaped}'\n"));
        }

        let list_path = temp_dir.join("concat_list.txt");
        std::fs::write(&list_path, list_content)
            .map_err(|e| format!("Failed to write concat list: {e}"))?;

        let mut cmd = hidden_command(&paths.ffmpeg);
        cmd.args(["-y", "-v", "error", "-f", "concat", "-safe", "0", "-i"])
            .arg(&list_path)
            .args(["-c", "copy"]);
        if is_mp4_family(output_path) {
            cmd.args(["-movflags", "+faststart"]);
        }

        let output = cmd
            .arg(output_path)
            .output()
            .map_err(|e| format!("Failed to run ffmpeg concat: {e}"))?;

        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(format!("FFmpeg merge failed: {}", err.trim()));
        }

        Ok(format!(
            "Merged {} segments ({})",
            segments.len(),
            match mode {
                CutMode::KeyframeSnap => "Keyframe Snap lossless",
                CutMode::SmartCut => "Smart Cut hybrid",
                CutMode::ExactCopy => "Exact stream copy",
            }
        ))
    })();

    let _ = std::fs::remove_dir_all(&temp_dir);
    res
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
