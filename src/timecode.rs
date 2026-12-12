/// Format seconds into `HH:MM:SS.mmm` for precise timeline display and FFmpeg arguments.
pub fn format_timecode(seconds: f64) -> String {
    let clamped = if seconds.is_finite() && seconds > 0.0 {
        seconds
    } else {
        0.0
    };
    let total_ms = (clamped * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_sec = total_ms / 1000;
    let secs = total_sec % 60;
    let mins = (total_sec / 60) % 60;
    let hours = total_sec / 3600;
    format!("{hours:02}:{mins:02}:{secs:02}.{ms:03}")
}

/// Parse `HH:MM:SS.mmm`, `MM:SS.mmm`, or plain seconds (e.g. `12.5`) into seconds.
pub fn parse_timecode(input: &str) -> Option<f64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }

    let parts: Vec<&str> = s.split(':').collect();
    match parts.len() {
        1 => {
            let secs: f64 = parts[0].parse().ok()?;
            if secs.is_finite() && secs >= 0.0 {
                Some(secs)
            } else {
                None
            }
        }
        2 => {
            let mins: f64 = parts[0].parse().ok()?;
            let secs: f64 = parts[1].parse().ok()?;
            if mins >= 0.0 && secs >= 0.0 {
                Some(mins * 60.0 + secs)
            } else {
                None
            }
        }
        3 => {
            let hours: f64 = parts[0].parse().ok()?;
            let mins: f64 = parts[1].parse().ok()?;
            let secs: f64 = parts[2].parse().ok()?;
            if hours >= 0.0 && mins >= 0.0 && secs >= 0.0 {
                Some(hours * 3600.0 + mins * 60.0 + secs)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Find the closest keyframe at or before `target_sec` (safe In-point for `-c copy`).
pub fn snap_to_prev_keyframe(keyframes: &[f64], target_sec: f64) -> f64 {
    if keyframes.is_empty() {
        return target_sec.max(0.0);
    }
    match keyframes.binary_search_by(|k| k.total_cmp(&target_sec)) {
        Ok(idx) => keyframes[idx],
        Err(0) => keyframes[0],
        Err(idx) => keyframes[idx - 1],
    }
}

/// Find the previous strictly-earlier keyframe relative to `current_sec`.
pub fn prev_keyframe(keyframes: &[f64], current_sec: f64) -> f64 {
    if keyframes.is_empty() {
        return (current_sec - 1.0).max(0.0);
    }
    const EPS: f64 = 0.015;
    for &kf in keyframes.iter().rev() {
        if kf < current_sec - EPS {
            return kf;
        }
    }
    keyframes[0]
}

/// Find the next strictly-later keyframe relative to `current_sec`.
pub fn next_keyframe(keyframes: &[f64], current_sec: f64, duration_sec: f64) -> f64 {
    if keyframes.is_empty() {
        return (current_sec + 1.0).min(duration_sec);
    }
    const EPS: f64 = 0.015;
    for &kf in keyframes {
        if kf > current_sec + EPS {
            return kf.min(duration_sec);
        }
    }
    duration_sec
}

/// Check if `sec` is within 40ms of a known keyframe.
pub fn is_near_keyframe(keyframes: &[f64], sec: f64) -> bool {
    if keyframes.is_empty() {
        return false;
    }
    const TOLERANCE: f64 = 0.04;
    match keyframes.binary_search_by(|k| k.total_cmp(&sec)) {
        Ok(_) => true,
        Err(idx) => {
            let prev_ok = idx > 0 && (sec - keyframes[idx - 1]).abs() <= TOLERANCE;
            let next_ok = idx < keyframes.len() && (keyframes[idx] - sec).abs() <= TOLERANCE;
            prev_ok || next_ok
        }
    }
}
