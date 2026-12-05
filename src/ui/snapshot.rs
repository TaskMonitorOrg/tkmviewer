//! Developer aid: with TKMVIEWER_SNAPSHOT_DIR set, the app waits for live data,
//! visits every tab, saves a PPM screenshot of each into that folder and quits.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::Tab;

pub struct Tour {
    dir: PathBuf,
    step: usize,
    next_at: Option<Instant>,
    shot_pending: bool,
}

impl Tour {
    pub fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("TKMVIEWER_SNAPSHOT_DIR")?);
        let _ = std::fs::create_dir_all(&dir);
        Some(Self { dir, step: 0, next_at: None, shot_pending: false })
    }

    /// Returns the tab to show, or None when the tour has nothing to change.
    pub fn tick(&mut self, ctx: &egui::Context, has_data: bool) -> Option<Tab> {
        ctx.request_repaint_after(Duration::from_millis(200));
        if self.step == 0 && self.next_at.is_none()
            && let Some((w, h)) = std::env::var("TKMVIEWER_SNAPSHOT_SIZE").ok().and_then(|v| {
                let (w, h) = v.split_once('x')?;
                Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
            })
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, h)));
        }
        let now = Instant::now();
        let Some(at) = self.next_at else {
            if has_data {
                self.next_at = Some(now + Duration::from_secs(12));
            }
            return None;
        };
        if now < at {
            return None;
        }
        if self.step >= Tab::ALL.len() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return None;
        }
        let tab = Tab::ALL[self.step];
        if !self.shot_pending {
            // Switch first, shoot after the tab has rendered a few frames.
            self.shot_pending = true;
            self.next_at = Some(now + Duration::from_millis(1500));
            return Some(tab);
        }
        let path = self.dir.join(format!("{}-{:?}.ppm", self.step + 1, tab).to_lowercase());
        ctx.request_screenshot(move |img| {
            let [w, h] = img.resolution();
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            for p in img.pixels() {
                out.extend_from_slice(&[p.r(), p.g(), p.b()]);
            }
            let _ = std::fs::write(&path, out);
        });
        self.shot_pending = false;
        self.step += 1;
        self.next_at = Some(now + Duration::from_millis(800));
        Some(tab)
    }
}
