#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ffmpeg;
mod timecode;

use ffmpeg::{
    cut_segment_with_mode, extract_preview_frame, format_file_size, locate_ffmpeg,
    merge_segments_with_mode, probe_video, CutMode, FfmpegPaths, VideoInfo,
};
use slint::{ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use timecode::{
    format_timecode, is_near_keyframe, next_keyframe, parse_timecode, prev_keyframe,
    snap_to_prev_keyframe,
};

slint::include_modules!();

struct AppState {
    ffmpeg: Option<FfmpegPaths>,
    video: Option<VideoInfo>,
    playhead_sec: f64,
    in_sec: f64,
    out_sec: f64,
    cut_mode: CutMode,
    segments: Vec<(f64, f64)>,
}

impl AppState {
    fn new(ffmpeg: Option<FfmpegPaths>) -> Self {
        Self {
            ffmpeg,
            video: None,
            playhead_sec: 0.0,
            in_sec: 0.0,
            out_sec: 0.0,
            cut_mode: CutMode::KeyframeSnap,
            segments: Vec::new(),
        }
    }

    fn compute_mode_hint(&self) -> String {
        match self.cut_mode {
            CutMode::KeyframeSnap => {
                "Keyframe Snap: 100% lossless stream copy (-c copy). In-point snaps to the nearest preceding keyframe."
                    .to_string()
            }
            CutMode::ExactCopy => {
                "Exact Copy: raw -c copy at your exact timestamp (no re-encoding; may freeze briefly until the next keyframe)."
                    .to_string()
            }
            CutMode::SmartCut => {
                let Some(v) = self.video.as_ref() else {
                    return "Smart Cut: re-encodes only the short leading GOP (In → next keyframe), then stream-copies the rest losslessly.".to_string();
                };
                if is_near_keyframe(&v.keyframes, self.in_sec) {
                    "Smart Cut: In-point is already on a keyframe — will run 100% lossless stream copy (0.00s re-encoded).".to_string()
                } else if let Some(next_kf) = v
                    .keyframes
                    .iter()
                    .copied()
                    .find(|&kf| kf > self.in_sec + 0.04 && kf < self.out_sec - 0.05)
                {
                    let head = next_kf - self.in_sec;
                    let tail = self.out_sec - next_kf;
                    format!(
                        "Smart Cut ready: will re-encode {head:.2}s lead-in GOP ({} matching) + stream-copy {tail:.2}s losslessly.",
                        v.video_codec
                    )
                } else {
                    let dur = (self.out_sec - self.in_sec).max(0.0);
                    format!(
                        "Smart Cut: clip lies within a single GOP — will re-encode {dur:.2}s ({}) for frame accuracy.",
                        v.video_codec
                    )
                }
            }
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    // Prefer Skia CPU software renderer (no GPU driver quirks, mirrors Kleaner's setup)
    let _ = slint::BackendSelector::new()
        .renderer_name("skia-software".into())
        .select();

    let ui = AppWindow::new()?;

    let ffmpeg_result = locate_ffmpeg();
    let ffmpeg_opt = match &ffmpeg_result {
        Ok(paths) => {
            ui.set_ffmpeg_ready(true);
            ui.set_ffmpeg_badge(
                if paths.is_bundled {
                    "FFmpeg Portable Ready"
                } else {
                    "FFmpeg (PATH) Ready"
                }
                .into(),
            );
            Some(paths.clone())
        }
        Err(err) => {
            ui.set_ffmpeg_ready(false);
            ui.set_ffmpeg_badge("FFmpeg Missing".into());
            ui.set_status_is_error(true);
            ui.set_status_text(err.clone().into());
            None
        }
    };

    let state = Arc::new(Mutex::new(AppState::new(ffmpeg_opt)));
    let preview_gen = Arc::new(AtomicU64::new(0));

    // Helper: trigger async preview decode for the latest playhead timestamp
    let trigger_preview = {
        let state = Arc::clone(&state);
        let preview_gen = Arc::clone(&preview_gen);
        let ui_weak = ui.as_weak();
        Arc::new(move |ts: f64| {
            let gen_id = preview_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let (ff_paths, video_path, vw, vh) = {
                let guard = state.lock().unwrap();
                let (Some(ff), Some(v)) = (guard.ffmpeg.clone(), guard.video.as_ref()) else {
                    return;
                };
                (ff, v.path.clone(), v.width, v.height)
            };

            let preview_gen_bg = Arc::clone(&preview_gen);
            let ui_weak_bg = ui_weak.clone();

            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(25));
                if preview_gen_bg.load(Ordering::SeqCst) != gen_id {
                    return;
                }

                if let Ok(frame) = extract_preview_frame(&ff_paths, &video_path, ts, vw, vh, 960) {
                    if preview_gen_bg.load(Ordering::SeqCst) != gen_id {
                        return;
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_weak_bg.upgrade() {
                            let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                &frame.rgb_bytes,
                                frame.width,
                                frame.height,
                            );
                            ui.set_preview_frame(Image::from_rgb8(buf));
                            ui.set_has_preview(true);
                        }
                    });
                }
            });
        })
    };

    // Helper: sync timeline numbers, mode hints & segments from AppState into Slint UI
    let sync_ui = {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        Arc::new(move || {
            let guard = state.lock().unwrap();
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };

            ui.set_playhead_sec(guard.playhead_sec as f32);
            ui.set_in_sec(guard.in_sec as f32);
            ui.set_out_sec(guard.out_sec as f32);
            ui.set_playhead_text(format_timecode(guard.playhead_sec).into());
            ui.set_in_text(format_timecode(guard.in_sec).into());
            ui.set_out_text(format_timecode(guard.out_sec).into());
            ui.set_clip_duration_text(
                format_timecode((guard.out_sec - guard.in_sec).max(0.0)).into(),
            );
            ui.set_cut_mode(guard.cut_mode as i32);
            ui.set_mode_hint(guard.compute_mode_hint().into());

            if let Some(v) = guard.video.as_ref() {
                ui.set_near_keyframe(is_near_keyframe(&v.keyframes, guard.playhead_sec));
            } else {
                ui.set_near_keyframe(false);
            }

            let seg_items: Vec<CutSegment> = guard
                .segments
                .iter()
                .enumerate()
                .map(|(idx, &(s, e))| CutSegment {
                    index: idx as i32,
                    start_text: format_timecode(s).into(),
                    end_text: format_timecode(e).into(),
                    duration_text: format_timecode((e - s).max(0.0)).into(),
                    start_sec: s as f32,
                    end_sec: e as f32,
                })
                .collect();
            let model = Rc::new(VecModel::from(seg_items));
            ui.set_segments(ModelRc::from(model));
        })
    };

    // ── Callback: Open Video ──
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        let trigger_preview = Arc::clone(&trigger_preview);
        let sync_ui = Arc::clone(&sync_ui);

        ui.on_open_video(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Open Video File")
                .add_filter(
                    "Video Files",
                    &["mp4", "mkv", "mov", "avi", "webm", "ts", "m4v", "flv", "wmv"],
                )
                .pick_file();

            let Some(path) = picked else {
                return;
            };

            let ff_paths = {
                let guard = state.lock().unwrap();
                match guard.ffmpeg.clone() {
                    Some(p) => p,
                    None => return,
                }
            };

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_busy(true);
                ui.set_status_is_error(false);
                ui.set_status_text("Probing video metadata & keyframe index...".into());
            }

            let state_bg = Arc::clone(&state);
            let ui_weak_bg = ui_weak.clone();
            let trigger_preview_bg = Arc::clone(&trigger_preview);
            let sync_ui_bg = Arc::clone(&sync_ui);

            std::thread::spawn(move || {
                let res = probe_video(&ff_paths, &path);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak_bg.upgrade() else {
                        return;
                    };
                    ui.set_is_busy(false);

                    match res {
                        Ok(info) => {
                            let meta = format!(
                                "{}×{} · {:.2} fps · {} / {} · {} · {} keyframes",
                                info.width,
                                info.height,
                                info.fps,
                                info.video_codec,
                                info.audio_codec,
                                format_file_size(info.file_size_bytes),
                                info.keyframes.len()
                            );

                            let mut kf_norm: Vec<f32> = Vec::new();
                            let max_ticks = 220usize;
                            let step = (info.keyframes.len() / max_ticks).max(1);
                            for &kf in info.keyframes.iter().step_by(step) {
                                kf_norm.push((kf / info.duration_sec).clamp(0.0, 1.0) as f32);
                            }

                            ui.set_has_video(true);
                            ui.set_has_preview(false);
                            ui.set_video_name(info.filename.clone().into());
                            ui.set_video_meta(meta.into());
                            ui.set_duration_sec(info.duration_sec as f32);
                            ui.set_duration_text(format_timecode(info.duration_sec).into());
                            ui.set_keyframe_positions(ModelRc::from(Rc::new(VecModel::from(
                                kf_norm,
                            ))));
                            ui.set_status_is_error(false);
                            ui.set_status_text(
                                "Loaded. Scrub timeline or step frame-by-frame, set In/Out, and choose Keyframe Snap or Smart Cut."
                                    .into(),
                            );

                            let duration = info.duration_sec;
                            {
                                let mut guard = state_bg.lock().unwrap();
                                guard.video = Some(info);
                                guard.playhead_sec = 0.0;
                                guard.in_sec = 0.0;
                                guard.out_sec = duration;
                                guard.segments.clear();
                            }

                            sync_ui_bg();
                            trigger_preview_bg(0.0);
                        }
                        Err(err) => {
                            ui.set_status_is_error(true);
                            ui.set_status_text(err.into());
                        }
                    }
                });
            });
        });
    }

    // ── Callback: Seek by normalized [0..1] timeline position ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let trigger_preview = Arc::clone(&trigger_preview);
        ui.on_seek_normalized(move |norm| {
            let new_ts = {
                let mut guard = state.lock().unwrap();
                let Some(v) = guard.video.as_ref() else {
                    return;
                };
                let ts = (norm as f64).clamp(0.0, 1.0) * v.duration_sec;
                guard.playhead_sec = ts;
                ts
            };
            sync_ui();
            trigger_preview(new_ts);
        });
    }

    // ── Callback: Step by N frames ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let trigger_preview = Arc::clone(&trigger_preview);
        ui.on_step_frames(move |delta| {
            let new_ts = {
                let mut guard = state.lock().unwrap();
                let Some(v) = guard.video.as_ref() else {
                    return;
                };
                let frame_dur = 1.0 / v.fps.max(1.0);
                let ts = (guard.playhead_sec + (delta as f64) * frame_dur)
                    .clamp(0.0, v.duration_sec);
                guard.playhead_sec = ts;
                ts
            };
            sync_ui();
            trigger_preview(new_ts);
        });
    }

    // ── Callback: Step by N seconds ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let trigger_preview = Arc::clone(&trigger_preview);
        ui.on_step_seconds(move |delta| {
            let new_ts = {
                let mut guard = state.lock().unwrap();
                let Some(v) = guard.video.as_ref() else {
                    return;
                };
                let ts = (guard.playhead_sec + delta as f64).clamp(0.0, v.duration_sec);
                guard.playhead_sec = ts;
                ts
            };
            sync_ui();
            trigger_preview(new_ts);
        });
    }

    // ── Callback: Step to Previous / Next Keyframe ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let trigger_preview = Arc::clone(&trigger_preview);
        ui.on_step_keyframe(move |dir| {
            let new_ts = {
                let mut guard = state.lock().unwrap();
                let Some(v) = guard.video.as_ref() else {
                    return;
                };
                let ts = if dir < 0 {
                    prev_keyframe(&v.keyframes, guard.playhead_sec)
                } else {
                    next_keyframe(&v.keyframes, guard.playhead_sec, v.duration_sec)
                };
                guard.playhead_sec = ts;
                ts
            };
            sync_ui();
            trigger_preview(new_ts);
        });
    }

    // ── Callback: Set In at Playhead ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let ui_weak = ui.as_weak();
        ui.on_set_in_at_playhead(move || {
            let msg = {
                let mut guard = state.lock().unwrap();
                let Some(v) = guard.video.as_ref() else {
                    return;
                };
                let raw = guard.playhead_sec;
                let final_in = if guard.cut_mode == CutMode::KeyframeSnap {
                    snap_to_prev_keyframe(&v.keyframes, raw)
                } else {
                    raw
                };
                guard.in_sec = final_in.min(guard.out_sec - 0.01).max(0.0);
                if guard.cut_mode == CutMode::KeyframeSnap && (final_in - raw).abs() > 0.02 {
                    format!(
                        "In-point snapped to preceding keyframe ({}) for clean lossless cut.",
                        format_timecode(guard.in_sec)
                    )
                } else {
                    format!("In-point set to {}.", format_timecode(guard.in_sec))
                }
            };
            sync_ui();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_is_error(false);
                ui.set_status_text(msg.into());
            }
        });
    }

    // ── Callback: Set Out at Playhead ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let ui_weak = ui.as_weak();
        ui.on_set_out_at_playhead(move || {
            let msg = {
                let mut guard = state.lock().unwrap();
                let Some(v) = guard.video.as_ref() else {
                    return;
                };
                guard.out_sec = guard
                    .playhead_sec
                    .max(guard.in_sec + 0.01)
                    .min(v.duration_sec);
                format!("Out-point set to {}.", format_timecode(guard.out_sec))
            };
            sync_ui();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_is_error(false);
                ui.set_status_text(msg.into());
            }
        });
    }

    // ── Callback: Manual In/Out Timecode Edit ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let trigger_preview = Arc::clone(&trigger_preview);
        let ui_weak = ui.as_weak();
        ui.on_apply_in_text(move |txt| {
            if let Some(sec) = parse_timecode(txt.as_str()) {
                let target = {
                    let mut guard = state.lock().unwrap();
                    let Some(v) = guard.video.as_ref() else {
                        return;
                    };
                    let clamped = sec.clamp(0.0, v.duration_sec);
                    let final_in = if guard.cut_mode == CutMode::KeyframeSnap {
                        snap_to_prev_keyframe(&v.keyframes, clamped)
                    } else {
                        clamped
                    };
                    guard.in_sec = final_in.min(guard.out_sec - 0.01).max(0.0);
                    guard.playhead_sec = guard.in_sec;
                    guard.in_sec
                };
                sync_ui();
                trigger_preview(target);
            } else if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_is_error(true);
                ui.set_status_text("Invalid In timecode. Use HH:MM:SS.mmm or seconds.".into());
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let trigger_preview = Arc::clone(&trigger_preview);
        let ui_weak = ui.as_weak();
        ui.on_apply_out_text(move |txt| {
            if let Some(sec) = parse_timecode(txt.as_str()) {
                let target = {
                    let mut guard = state.lock().unwrap();
                    let Some(v) = guard.video.as_ref() else {
                        return;
                    };
                    guard.out_sec = sec.clamp(guard.in_sec + 0.01, v.duration_sec);
                    guard.playhead_sec = guard.out_sec;
                    guard.out_sec
                };
                sync_ui();
                trigger_preview(target);
            } else if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_is_error(true);
                ui.set_status_text("Invalid Out timecode. Use HH:MM:SS.mmm or seconds.".into());
            }
        });
    }

    // ── Callback: Switch Cut Mode ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        ui.on_set_cut_mode(move |mode_int| {
            {
                let mut guard = state.lock().unwrap();
                guard.cut_mode = CutMode::from_i32(mode_int);
            }
            sync_ui();
        });
    }

    // ── Callback: Segment Queue Management ──
    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        ui.on_add_segment(move || {
            {
                let mut guard = state.lock().unwrap();
                if guard.out_sec > guard.in_sec {
                    let seg = (guard.in_sec, guard.out_sec);
                    guard.segments.push(seg);
                }
            }
            sync_ui();
        });
    }

    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        ui.on_remove_segment(move |idx| {
            {
                let mut guard = state.lock().unwrap();
                if idx >= 0 && (idx as usize) < guard.segments.len() {
                    guard.segments.remove(idx as usize);
                }
            }
            sync_ui();
        });
    }

    {
        let state = Arc::clone(&state);
        let sync_ui = Arc::clone(&sync_ui);
        let trigger_preview = Arc::clone(&trigger_preview);
        ui.on_jump_to_segment(move |idx| {
            let start = {
                let mut guard = state.lock().unwrap();
                if idx >= 0 && (idx as usize) < guard.segments.len() {
                    let (s, e) = guard.segments[idx as usize];
                    guard.in_sec = s;
                    guard.out_sec = e;
                    guard.playhead_sec = s;
                    Some(s)
                } else {
                    None
                }
            };
            if let Some(ts) = start {
                sync_ui();
                trigger_preview(ts);
            }
        });
    }

    // ── Callback: Export Current [In -> Out] ──
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_export_current(move || {
            let (ff_paths, info, start, end, mode) = {
                let guard = state.lock().unwrap();
                let (Some(ff), Some(v)) = (guard.ffmpeg.clone(), guard.video.clone()) else {
                    return;
                };
                (ff, v, guard.in_sec, guard.out_sec, guard.cut_mode)
            };

            let suffix = if mode == CutMode::SmartCut {
                "smartcut"
            } else {
                "cut"
            };
            let default_name = suggest_output_name(&info.path, suffix);
            let Some(out_path) = pick_save_path(&info.path, &default_name) else {
                return;
            };

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_busy(true);
                ui.set_status_is_error(false);
                ui.set_status_text(
                    if mode == CutMode::SmartCut {
                        "Running Smart Cut (encoding short lead-in GOP + lossless stream copy)..."
                    } else {
                        "Remuxing lossless clip with FFmpeg (-c copy)..."
                    }
                    .into(),
                );
            }

            let ui_weak_bg = ui_weak.clone();
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                let res = cut_segment_with_mode(&ff_paths, &info, &out_path, start, end, mode);
                let elapsed = started.elapsed().as_secs_f64();

                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak_bg.upgrade() else {
                        return;
                    };
                    ui.set_is_busy(false);
                    match res {
                        Ok(detail) => {
                            ui.set_status_is_error(false);
                            ui.set_status_text(
                                format!(
                                    "Done in {:.2}s ({}) → {}",
                                    elapsed,
                                    detail,
                                    out_path.display()
                                )
                                .into(),
                            );
                        }
                        Err(err) => {
                            ui.set_status_is_error(true);
                            ui.set_status_text(err.into());
                        }
                    }
                });
            });
        });
    }

    // ── Callback: Export All Segments Merged ──
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_export_segments_merged(move || {
            let (ff_paths, info, segs, mode) = {
                let guard = state.lock().unwrap();
                let (Some(ff), Some(v)) = (guard.ffmpeg.clone(), guard.video.clone()) else {
                    return;
                };
                (ff, v, guard.segments.clone(), guard.cut_mode)
            };

            if segs.is_empty() {
                return;
            }

            let default_name = suggest_output_name(&info.path, "merged");
            let Some(out_path) = pick_save_path(&info.path, &default_name) else {
                return;
            };

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_busy(true);
                ui.set_status_is_error(false);
                ui.set_status_text(
                    format!("Cutting & merging {} segments...", segs.len()).into(),
                );
            }

            let ui_weak_bg = ui_weak.clone();
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                let res = merge_segments_with_mode(&ff_paths, &info, &out_path, &segs, mode);
                let elapsed = started.elapsed().as_secs_f64();

                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak_bg.upgrade() else {
                        return;
                    };
                    ui.set_is_busy(false);
                    match res {
                        Ok(detail) => {
                            ui.set_status_is_error(false);
                            ui.set_status_text(
                                format!(
                                    "Done in {:.2}s ({}) → {}",
                                    elapsed,
                                    detail,
                                    out_path.display()
                                )
                                .into(),
                            );
                        }
                        Err(err) => {
                            ui.set_status_is_error(true);
                            ui.set_status_text(err.into());
                        }
                    }
                });
            });
        });
    }

    // ── Callback: Export Each Segment as a Separate File ──
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_export_segments_separate(move || {
            let (ff_paths, info, segs, mode) = {
                let guard = state.lock().unwrap();
                let (Some(ff), Some(v)) = (guard.ffmpeg.clone(), guard.video.clone()) else {
                    return;
                };
                (ff, v, guard.segments.clone(), guard.cut_mode)
            };

            if segs.is_empty() {
                return;
            }

            let Some(out_dir) = rfd::FileDialog::new()
                .set_title("Choose Output Folder for Clips")
                .pick_folder()
            else {
                return;
            };

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_busy(true);
                ui.set_status_is_error(false);
                ui.set_status_text(
                    format!("Exporting {} separate clips...", segs.len()).into(),
                );
            }

            let ui_weak_bg = ui_weak.clone();
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                let stem = info
                    .path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("clip");
                let ext = info
                    .path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("mp4");

                let mut result = Ok(());
                for (i, &(start, end)) in segs.iter().enumerate() {
                    let clip_path = out_dir.join(format!("{stem}_part{:02}.{ext}", i + 1));
                    if let Err(err) =
                        cut_segment_with_mode(&ff_paths, &info, &clip_path, start, end, mode)
                    {
                        result = Err(err);
                        break;
                    }
                }
                let elapsed = started.elapsed().as_secs_f64();

                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak_bg.upgrade() else {
                        return;
                    };
                    ui.set_is_busy(false);
                    match result {
                        Ok(()) => {
                            ui.set_status_is_error(false);
                            ui.set_status_text(
                                format!(
                                    "Exported {} clips in {:.2}s → {}",
                                    segs.len(),
                                    elapsed,
                                    out_dir.display()
                                )
                                .into(),
                            );
                        }
                        Err(err) => {
                            ui.set_status_is_error(true);
                            ui.set_status_text(err.into());
                        }
                    }
                });
            });
        });
    }

    ui.run()
}

fn suggest_output_name(input: &PathBuf, suffix: &str) -> String {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let ext = input
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4");
    format!("{stem}_{suffix}.{ext}")
}

fn pick_save_path(input: &PathBuf, default_name: &str) -> Option<PathBuf> {
    let ext = input
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4");
    let mut dialog = rfd::FileDialog::new()
        .set_title("Save Video")
        .set_file_name(default_name)
        .add_filter("Same Container", &[ext]);
    if let Some(parent) = input.parent() {
        dialog = dialog.set_directory(parent);
    }
    dialog.save_file()
}
