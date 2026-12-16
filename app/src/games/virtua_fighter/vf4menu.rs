//! Evolution's menu artwork, laid out in its native 512 x 448 coordinates.
use kumite_game::virtua_fighter::vf4;
mod files;
mod input;
#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
use anyhow::Result;
use egui::{pos2, Color32, Rect, TextureHandle};
use kumite_game::virtua_fighter::vf4::{
    menu::{Action, Menu},
    menu_animation::{approach, Clock, Cursor},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

#[derive(Clone)]
struct MainRow {
    frame: usize,
    index: usize,
    offset: [f32; 2],
    delay: u32,
    glow: f32,
    leaving: bool,
}

struct MainVisual {
    cursor: Cursor,
    clock: Clock,
    rows: Vec<MainRow>,
    title: usize,
    old_title: Option<usize>,
    old_selected: Option<usize>,
    exiting: Option<Action>,
    entering: bool,
    cues: Vec<&'static str>,
    selected: usize,
    name: String,
    pika_origin: [f32; 2],
    ticks: u32,
    entrance: u32,
}

impl MainVisual {
    fn new(menu: &Menu, width: f32) -> Self {
        Self {
            cursor: Cursor::new(menu.selected() as f32 * 36.0, width),
            clock: Clock::default(),
            rows: menu.rows().enumerate().map(|(index, e)| MainRow { frame: e.frame, index, offset: [0.0; 2], delay: 0, glow: f32::from(index == menu.selected()), leaving: false }).collect(),
            title: menu.current().title,
            old_title: None,
            old_selected: None,
            exiting: None,
            entering: false,
            cues: Vec::new(),
            selected: menu.selected(),
            name: menu.current().name.clone(),
            pika_origin: [62.0 + width, 96.0 + menu.selected() as f32 * 36.0],
            ticks: 0,
            entrance: 60,
        }
    }

    fn step(&mut self) {
        self.cursor.step();
        self.ticks = self.ticks.wrapping_add(1);
        self.entrance = self.entrance.saturating_add(1);
        for row in &mut self.rows {
            if row.delay > 0 {
                row.delay -= 1;
                continue;
            }
            approach(&mut row.offset[0], if row.leaving { 250.0 } else { 0.0 }, 0.1, 0.15);
            approach(&mut row.offset[1], 0.0, 0.28, 0.15);
            if row.leaving || row.index != self.selected {
                row.glow *= 0.9;
                if row.glow <= 0.1 {
                    row.glow = 0.0;
                }
            } else {
                row.glow = (row.glow + 0.1).min(1.0);
            }
        }
        self.rows.retain(|r| !r.leaving || r.offset[0] < 250.0);
        if self.entering && self.rows.iter().all(|r| r.delay == 0 && r.offset == [0.0; 2]) {
            self.entering = false;
            self.cues.push("move");
        }
    }
}

pub struct Front {
    pub menu: Menu,
    main: Option<MainVisual>,
    pub main_config: Value,
    se: Value,
    root: PathBuf,
    dsp: Value,
    text: Value,
    pause_text: Value,
    training_text: Value,
    training_windows: Value,
    training_sounds: Value,
    training_icons: Value,
    training_input: Value,
    sky: Value,
    selector: Value,
    personal_text: Value,
    records: crate::save::Records,
    pub profiles: vf4::versus::Profiles,
    selection_started: Option<f64>,
    texture_context: Option<egui::Context>,
    textures: HashMap<String, Option<TextureHandle>>,
    sets: HashMap<String, Value>,
    pub selection: Option<Selection>,
    pub notice: Option<String>,
}

impl Front {
    pub fn load(root: &Path) -> Result<Self> {
        let modes: Value = serde_json::from_slice(&kumite_fs::read(&root.join("gameplay/modes.json"))?)?;
        let dsp = serde_json::from_slice(&kumite_fs::read(&root.join("ui/dsp_mainsel.json"))?)?;
        let text = kumite_fs::read(&root.join("ui/text/lc_mainsel.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let sky = kumite_fs::read(&root.join("ui/selector_sky.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let pause_text = kumite_fs::read(&root.join("ui/text/pause.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Ok(Self {
            menu: Menu::parse(&modes)?,
            main: None,
            main_config: modes["main_menu"].clone(),
            se: kumite_fs::read(&root.join("audio/se.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(),
            root: root.to_owned(),
            dsp,
            text,
            pause_text,
            training_text: kumite_fs::read(&root.join("ui/text/trn_free.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(),
            training_windows: modes["free_training"]["windows"].clone(),
            training_sounds: modes["free_training"]["sounds"].clone(),
            training_icons: modes["free_training"]["command_icons"].clone(),
            training_input: kumite_fs::read(&root.join("gameplay/command_training.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or_default()["input_display"].clone(),
            sky,
            selector: modes["selector"].clone(),
            personal_text: kumite_fs::read(&root.join("ui/text/uf_message.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(),
            records: crate::save::Records::load(&[], &[]),
            profiles: Default::default(),
            selection_started: None,
            texture_context: None,
            textures: HashMap::new(),
            sets: HashMap::new(),
            selection: None,
            notice: None,
        })
    }

    fn texture(&mut self, ctx: &egui::Context, file: &str) -> Option<TextureHandle> {
        // The menu and each fight own separate egui contexts. Texture IDs are
        // local to a context: reusing a menu handle in the fight can silently
        // display a HUD atlas with the same numeric ID.
        if self.texture_context.as_ref() != Some(ctx) {
            self.textures.clear();
            self.texture_context = Some(ctx.clone());
        }
        let additive = self.main_config["additive_images"].as_array().map_or(file == "ui/dsp_mainsel/hikari.png", |files| files.iter().any(|f| f.as_str() == Some(file)));
        let brightness = if file.starts_with("ui/selector_sky/") { self.sky["brightness"].as_f64().unwrap_or(1.0) as f32 } else { 1.0 };
        self.textures
            .entry(file.to_owned())
            .or_insert_with(|| match crate::art::load_png(&self.root.join(file)) {
                Ok(mut img) => {
                    if additive {
                        // The PS2 uses an additive RGB sprite, not its opaque
                        // atlas alpha. Store that blend in the texture itself.
                        for pixel in img.pixels_mut() {
                            *pixel = crate::art::additive(*pixel);
                        }
                    }
                    if brightness != 1.0 {
                        for p in img.pixels_mut() {
                            let rgb = [p.r(), p.g(), p.b()].map(|v| (v as f32 * brightness).min(255.0) as u8);
                            *p = Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], p.a());
                        }
                    }
                    Some(ctx.load_texture(file, img, egui::TextureOptions::LINEAR))
                }
                Err(e) => {
                    log::warn!("{file}: {e:#}");
                    None
                }
            })
            .clone()
    }

    fn image(&mut self, ctx: &egui::Context, file: &str, src: [f32; 4], dst: [f32; 4], alpha: u8) {
        self.image_tint(ctx, file, src, dst, Color32::from_white_alpha(alpha));
    }

    fn image_tint(&mut self, ctx: &egui::Context, file: &str, mut src: [f32; 4], mut dst: [f32; 4], tint: Color32) {
        let Some(t) = self.texture(ctx, file) else { return };
        for axis in 0..2 {
            if dst[axis] > dst[axis + 2] {
                dst.swap(axis, axis + 2);
                src.swap(axis, axis + 2);
            }
        }
        let [w, h] = t.resolution().map(|v| v as f32);
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        ctx.layer_painter(egui::LayerId::background()).with_clip_rect(screen).image(
            t.id(),
            Rect::from_min_max(at(dst[0], dst[1]), at(dst[2], dst[3])),
            Rect::from_min_max(pos2(src[0] / w, src[1] / h), pos2(src[2] / w, src[3] / h)),
            tint,
        );
    }

    fn frame(&mut self, ctx: &egui::Context, layout: usize, frame: usize, offset: [f32; 2], alpha: u8) {
        let sprites = cels(&self.dsp, &self.dsp["layouts"][layout], frame, offset);
        for (file, src, dst) in sprites {
            self.image(ctx, &file, src, dst, alpha);
        }
    }

    fn set_frame(&mut self, ctx: &egui::Context, set: &str, layout: Option<usize>, frame: usize, offset: [f32; 2]) {
        self.set_frame_style(ctx, set, (layout, frame), offset, [1.0; 2], Color32::WHITE);
    }

    fn set_frame_style(&mut self, ctx: &egui::Context, set: &str, key: (Option<usize>, usize), offset: [f32; 2], scale: [f32; 2], tint: Color32) {
        let root = &self.root;
        let data = self.sets.entry(set.to_owned()).or_insert_with(|| kumite_fs::read(&root.join(format!("ui/{set}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default());
        let l = key.0.map_or(&*data, |i| &data["layouts"][i]);
        let sprites = cels(data, l, key.1, [0.0; 2]);
        for (file, src, mut dst) in sprites {
            for (i, coordinate) in dst.iter_mut().enumerate() {
                let axis = i % 2;
                let origin = [256.0, 224.0][axis];
                *coordinate = (*coordinate - origin) * scale[axis] + origin + offset[axis];
            }
            self.image_tint(ctx, &file, src, dst, tint);
        }
    }

    pub fn draw(&mut self, ctx: &egui::Context) {
        if self.selection.is_some() {
            self.draw_selection(ctx);
            return;
        }
        if self.selection_started.take().is_some() {
            self.enter_main();
        }
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(ctx.content_rect(), 0.0, Color32::BLACK);
        self.image(ctx, "ui/wallpaper/wp_001.png", [0.0, 0.0, 512.0, 448.0], [0.0, 0.0, 512.0, 448.0], 255);
        self.sync_main();
        if let Some(visual) = self.main.as_mut() {
            let ticks = visual.clock.ticks(ctx.input(|i| i.time));
            for _ in 0..ticks {
                visual.step();
            }
        }
        self.main_backdrop(ctx);
        self.main_rings(ctx);
        self.main_title(ctx);
        let Some(visual) = self.main.as_ref() else { return };
        let rows = visual.rows.clone();
        let y = visual.cursor.y.value;
        let width = visual.cursor.width.value;
        let phase = visual.cursor.phase;
        let old_selected = visual.old_selected;
        for row in &rows {
            let alpha = (1.0 - if row.offset[0] != 0.0 { row.offset[0].abs() / 250.0 } else { row.offset[1].abs() / 200.0 }).clamp(0.0, 1.0);
            self.frame(ctx, 2, row.index + 7, row.offset, (alpha * 255.0) as u8);
            if !(row.leaving && old_selected == Some(row.frame)) {
                self.frame(ctx, 1, row.frame, row.offset, (alpha * 255.0) as u8);
            }
        }
        self.main_cursor_effects(ctx, y);
        self.frame(ctx, 0, 0, [0.0, y], 255);
        self.frame(ctx, 0, 1, [0.0, y], 255);
        self.image(ctx, "ui/dsp_mainsel/csr_etc.png", [56.5, 0.5, 63.5, 39.5], [33.0, 76.0 + y, 49.0 + width, 116.0 + y], 255);
        self.frame(ctx, 0, 3, [width, y], 255);
        for row in &rows {
            if row.leaving && old_selected == Some(row.frame) {
                continue;
            }
            let mut alpha = row.glow;
            let mut offset = row.offset;
            if !row.leaving && row.index == self.menu.selected() {
                let target_width = self.label_width(row.frame);
                if (0..=2).contains(&phase) {
                    alpha = 0.0;
                }
                if phase == 1 {
                    offset[0] -= (target_width - width).max(0.0);
                }
                if phase == 3 {
                    alpha *= (width / target_width).clamp(0.0, 1.0);
                }
            }
            alpha *= (1.0 - offset[1].abs() / 200.0).clamp(0.0, 1.0);
            self.frame(ctx, 4, row.frame, offset, (alpha * 255.0) as u8);
        }
        if (0..=1).contains(&phase)
            && let Some(frame) = old_selected
        {
            let offset = [-(self.label_width(frame) - width).max(0.0), 0.0];
            self.frame(ctx, 4, frame, offset, 255);
        }
        self.main_pika(ctx);
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        painter.rect_filled(Rect::from_min_max(at(24.0, 312.0), at(488.0, 422.0)), 0.0, Color32::from_rgb(0, 170, 170));
        self.window(ctx, [16.0, 304.0, 496.0, 430.0]);
        let label = self.menu.current().label.as_str();
        let info = self.notice.as_deref().unwrap_or(match label {
            "ARCADE" => "Fight against CPU-controlled opponents.",
            "TRAINING" => "Improve your fighting skills and techniques.",
            "FREE" => "Adjust settings to practice for any situation.",
            "COMMAND" => "Practice your character's commands.",
            "KUMITE" => "QUEST",
            "EXIT" => "Return to the previous menu.",
            _ => label,
        });
        // MainSel clears its description while the selected row/cursor is
        // changing; showing the next help text over the old label jumps ahead.
        if self.main_ready(false) {
            if self.notice.is_some() || self.text.is_null() {
                painter.text(at(32.0, 322.0), egui::Align2::LEFT_TOP, info, egui::FontId::proportional(screen.height() * 16.0 / 448.0), Color32::BLACK);
            } else {
                self.description(ctx, self.menu.current().help);
            }
        }
        painter.text(
            at(478.0, 402.0),
            egui::Align2::RIGHT_BOTTOM,
            if cfg!(target_os = "android") { "P: OK     G: BACK" } else { "ENTER: OK     ESC: BACK" },
            egui::FontId::proportional(screen.height() * 12.0 / 448.0),
            Color32::BLACK,
        );
        let Some(v) = self.main.as_ref() else { return };
        if v.exiting.is_some() {
            // Original mode-mask fade overlaps the row/cursor exit.
            let opacity = ((v.cursor.frame as f32 - 5.0) / 25.0).clamp(0.0, 1.0);
            painter.rect_filled(screen, 0.0, Color32::from_black_alpha((opacity * 255.0) as u8));
        }
    }

    pub fn training_sound(&self, cue: &str) -> Option<PathBuf> {
        let spec = &self.training_sounds[cue];
        let bank = spec["bank"].as_str()?;
        let key = format!("{}_{}", spec["set"].as_u64()?, spec["sequence"].as_u64()?);
        self.se["banks"][bank]["sequences"][key].as_str().map(|file| self.root.join(file))
    }

    pub fn menu_sound(&self, cue: &str) -> Option<PathBuf> {
        let spec = &self.main_config["sounds"][cue];
        // Format-6 packs made before direct MainSel requests were exported.
        let (bank, sequence) = match cue {
            "move" => ("SE_PS2_COMMON", 2),
            "confirm" => ("SE_PS2_UNQ_SELECTOR", 3),
            "submenu" => ("SE_PS2_UNQ_SELECTOR", 0),
            "open" => ("SE_PS2_UNQ_SELECTOR", 4),
            "restore" => ("SE_PS2_COMMON", 7),
            "mask" => ("SE_PS2_COMMON", 6),
            "selector_move" => ("SE_SYSTEM", 0),
            "selector_confirm" => ("SE_SYSTEM", 1),
            _ => return None,
        };
        let bank = spec["bank"].as_str().unwrap_or(bank);
        let set = u64::from(!cue.starts_with("selector_"));
        let key = format!("{}_{}", spec["set"].as_u64().unwrap_or(set), spec["sequence"].as_u64().unwrap_or(sequence));
        self.se["banks"][bank]["sequences"][key].as_str().map(|file| self.root.join(file))
    }

    fn label_width(&self, frame: usize) -> f32 {
        let d = numbers(&self.dsp["layouts"][4]["frames"][frame]["sprites"][0]["dst"]).unwrap_or([0.0; 4]);
        d[2] - d[0]
    }

    pub fn main_ready(&self, moving: bool) -> bool {
        self.main.as_ref().is_none_or(|v| v.exiting.is_none() && !v.entering && v.cursor.phase == -1 && (moving || v.cursor.ready()))
    }

    pub fn enter_main(&mut self) {
        self.main = None;
        self.sync_main();
        let Some(v) = self.main.as_mut() else { return };
        v.entrance = 0;
        v.entering = true;
        v.cursor.frame = 0;
        let count = v.rows.len();
        for row in &mut v.rows {
            row.offset[1] = -200.0;
            row.delay = 1 + (count - 1 - row.index) as u32 * 2;
        }
    }

    pub fn sync_main(&mut self) {
        let width = self.label_width(self.menu.current().frame);
        let v = self.main.get_or_insert_with(|| MainVisual::new(&self.menu, width));
        if v.name == self.menu.current().name {
            return;
        }
        let submenu = v.title != self.menu.current().title;
        v.pika_origin = [62.0 + v.cursor.width.value, 96.0 + v.cursor.y.value];
        v.cursor.select(self.menu.selected() as f32 * 36.0, width, submenu);
        if submenu {
            v.old_selected = v.rows.iter().find(|r| !r.leaving && r.index == v.selected).map(|r| r.frame);
            v.old_title = Some(v.title);
            v.title = self.menu.current().title;
            for row in &mut v.rows {
                row.leaving = true;
                row.delay = 1 + row.index as u32 * 4;
            }
            let count = self.menu.rows().count();
            v.rows.extend(self.menu.rows().enumerate().map(|(index, e)| MainRow {
                frame: e.frame,
                index,
                offset: [0.0, -200.0],
                delay: 1 + (count - 1 - index) as u32 * 4,
                glow: 0.0,
                leaving: false,
            }));
        }
        v.selected = self.menu.selected();
        v.name = self.menu.current().name.clone();
    }

    pub fn hide_main(&mut self, action: Action) {
        self.sync_main();
        let Some(v) = self.main.as_mut() else { return };
        v.old_title = Some(v.title);
        v.old_selected = v.rows.iter().find(|r| !r.leaving && r.index == v.selected).map(|r| r.frame);
        v.pika_origin = [62.0 + v.cursor.width.value, 96.0 + v.cursor.y.value];
        v.cursor.select(0.0, 0.0, true);
        v.exiting = Some(action);
        let count = v.rows.len();
        for (i, row) in v.rows.iter_mut().enumerate() {
            row.leaving = true;
            row.delay = (count - i - 1) as u32 * 2;
        }
    }

    pub fn main_events(&mut self) -> (Vec<PathBuf>, Option<Action>) {
        let Some(v) = self.main.as_mut() else { return (Vec::new(), None) };
        let cues = std::mem::take(&mut v.cues);
        let action = if v.cursor.frame >= 40 { v.exiting.take() } else { None };
        (cues.into_iter().filter_map(|cue| self.menu_sound(cue)).collect(), action)
    }

    fn main_title(&mut self, ctx: &egui::Context) {
        let Some(v) = self.main.as_ref() else { return };
        let (frame, title, old) = (v.cursor.frame, v.title, v.old_title);
        let t = ((frame as f32 - 30.0) / 30.0).clamp(0.0, 1.0);
        if v.exiting.is_none() {
            self.frame(ctx, 8, title, [0.0; 2], ((1.0 - t) * 255.0) as u8);
            self.frame(ctx, 7, title, [0.0; 2], (t * 255.0) as u8);
        }
        if let Some(old) = old.filter(|_| frame < 30) {
            let t = frame as f32 / 30.0;
            let sprites = cels(&self.dsp, &self.dsp["layouts"][7], old, [0.0; 2]);
            for (file, src, mut dst) in sprites {
                let center = [(dst[0] + dst[2]) * 0.5, (dst[1] + dst[3]) * 0.5];
                for (i, coordinate) in dst.iter_mut().enumerate() {
                    *coordinate = center[i % 2] + (*coordinate - center[i % 2]) * [1.0 + 2.0 * t, 1.0 - t][i % 2];
                }
                self.image(ctx, &file, src, dst, ((1.0 - t) * 255.0) as u8);
            }
        }
    }

    fn main_pika(&mut self, ctx: &egui::Context) {
        let Some(v) = self.main.as_ref() else { return };
        let frame = v.cursor.frame as f32;
        if frame >= 70.0 {
            return;
        }
        let [x, y] = v.pika_origin;
        let (position, scale) = if frame < 10.0 {
            ([x, y], frame / 10.0)
        } else if frame < 30.0 {
            let distance = (x - 19.0 + y - 53.0) * (frame - 10.0) / 20.0;
            ([19.0 + (x - 19.0 - distance).max(0.0), y - (distance - (x - 19.0)).max(0.0)], 1.0)
        } else {
            let d = numbers(&self.dsp["layouts"][7]["frames"][v.title]["sprites"][0]["dst"]).unwrap_or([0.0; 4]);
            ([19.0 + (d[2] - d[0]) * ((frame - 30.0) / 30.0).min(1.0), 53.0], ((70.0 - frame) / 10.0).min(1.0))
        };
        let angle = (frame * 10.0).to_radians();
        let intensity = 0.9 + angle.sin().abs();
        let Some(texture) = self.texture(ctx, "ui/dsp_mainsel/hikari.png") else { return };
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let (sin, cos) = angle.sin_cos();
        let mut mesh = egui::Mesh::with_texture(texture.id());
        for (x, y, u, v) in [(-64.0, -64.0, 0.0, 0.0), (64.0, -64.0, 1.0, 0.0), (64.0, 64.0, 1.0, 1.0), (-64.0, 64.0, 0.0, 1.0)] {
            let x1 = position[0] + (x * cos - y * sin) * scale;
            let y1 = position[1] + (x * sin + y * cos) * scale;
            mesh.vertices.push(egui::epaint::Vertex {
                pos: pos2(screen.left() + x1 * screen.width() / 512.0, screen.top() + y1 * screen.height() / 448.0),
                uv: pos2(u, v),
                color: crate::art::additive(Color32::WHITE),
            });
        }
        mesh.indices.extend([0, 1, 2, 0, 2, 3]);
        let painter = ctx.layer_painter(egui::LayerId::background()).with_clip_rect(screen);
        // GS additive alpha can exceed one; preserve the pulse with a second
        // additive pass instead of clipping its entire bright half-cycle.
        for strength in [intensity.min(1.0), (intensity - 1.0).max(0.0)] {
            if strength == 0.0 {
                continue;
            }
            let mut pass = mesh.clone();
            let color = crate::art::additive(Color32::from_white_alpha((strength * 255.0) as u8));
            for vertex in &mut pass.vertices {
                vertex.color = color;
            }
            painter.add(egui::Shape::mesh(pass));
        }
    }

    fn main_backdrop(&mut self, ctx: &egui::Context) {
        // MainSel's gb atlas is a four-part horizontal black gradient.
        // Init_Second_Req creates seven stretched strips covering the menu.
        // Its scanlines are identical, so one vertical stretch avoids seams.
        for (file, src, mut dst) in cels(&self.dsp, &self.dsp["layouts"][2], 0, [0.0; 2]) {
            dst[1] = 0.0;
            dst[3] = 448.0;
            self.image(ctx, &file, src, dst, 255);
        }
    }

    fn main_rings(&mut self, ctx: &egui::Context) {
        // Console_MainSel_DispRing / DispRingOne (0x25b140 / 0x25b7c0):
        // six independently rotating rings, centred at the title junction.
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let painter = ctx.layer_painter(egui::LayerId::background()).with_clip_rect(screen);
        let Some(v) = self.main.as_ref() else { return };
        let angles = v.cursor.ring_angles;
        let countdown = 60.0 - v.entrance.min(60) as f32;
        for (i, mut scale) in [0.15, 0.23, 0.33, 0.38, 0.55, 0.8].into_iter().enumerate() {
            let burst = countdown - [40.0, 32.0, 24.0, 16.0, 8.0, 0.0][i];
            if burst >= 20.0 {
                continue;
            }
            if burst > 0.0 {
                scale *= 1.0 + [24.0, 24.0, 20.0, 16.0, 12.0, 8.0][i] * burst / 20.0;
            }
            let Some(texture) = self.masked_ring(ctx, 2 + i % 2) else { continue };
            let (sin, cos) = angles[i].to_radians().sin_cos();
            let mut mesh = egui::Mesh::with_texture(texture.id());
            for (x, y, u, v) in [(-128.0, -128.0, 0.0, 0.0), (128.0, -128.0, 1.0, 0.0), (128.0, 128.0, 1.0, 1.0), (-128.0, 128.0, 0.0, 1.0)] {
                let px = 19.0 + (x * cos - y * sin) * scale * f32::from_bits(0x3f59_df52);
                let py = 53.0 + (x * sin + y * cos) * scale;
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: pos2(screen.left() + px * screen.width() / 512.0, screen.top() + py * screen.height() / 448.0),
                    uv: pos2(u, v),
                    color: Color32::from_white_alpha(if i < 3 { 76 } else { 38 }),
                });
            }
            mesh.indices.extend([0, 1, 2, 0, 2, 3]);
            painter.add(egui::Shape::mesh(mesh));
        }
    }

    fn main_cursor_effects(&mut self, ctx: &egui::Context, y: f32) {
        // Console_MainSel_DispCursorWindowSub: stretch the electric link
        // from the title junction to the cursor and send a spark up it.
        self.image_tint(ctx, "ui/dsp_mainsel/csr_etc.png", [48.5, 40.5, 63.5, 47.5], [11.0, 57.0, 27.0, 65.0 + y], crate::art::additive(Color32::WHITE));
        let Some(visual) = self.main.as_ref() else { return };
        let phase = (visual.ticks % 120) as f32;
        let remaining = 1.0 - phase / 120.0;
        let spark = 216.0 * remaining;
        if spark < 16.0 + y {
            for (file, src, dst) in cels(&self.dsp, &self.dsp["layouts"][0], 7, [0.0, spark]) {
                self.image_tint(ctx, &file, src, dst, crate::art::additive(Color32::WHITE));
            }
        }
        let opacity = |value: f32| ((value * 128.0).clamp(0.0, 127.0) as u8).saturating_mul(2);
        if remaining > 0.6 {
            let scale = 5.0 * (1.0 - remaining);
            let scale = if scale > 1.0 { 1.0 + (scale - 1.0) * 0.2 } else { scale };
            self.set_frame_style(ctx, "dsp_mainsel", (Some(6), 2), [19.0 - 256.0, 53.0 - 224.0], [scale; 2], Color32::from_white_alpha(opacity(0.7 * 3.3 * (remaining - 0.6))));
        }
        if remaining > 0.7 {
            let scale = 5.0 * (remaining - 0.7);
            self.set_frame_style(ctx, "dsp_mainsel", (Some(3), 0), [19.0 - 256.0, 53.0 - 224.0], [scale; 2], Color32::from_rgba_unmultiplied(0, 0, 255, opacity(1.5 * (remaining - 0.7))));
        }
    }

    fn masked_ring(&mut self, ctx: &egui::Context, gaps: usize) -> Option<TextureHandle> {
        // The original uses two or three rotated [0,-16,128,16] alpha-mask
        // rectangles. Precompose that static mask once per context; only the
        // resulting quad rotates each frame, with no per-frame image upload.
        let _ = self.texture(ctx, "ui/dsp_mainsel/ring.png")?;
        let key = format!("main-ring-{gaps}");
        let root = &self.root;
        self.textures
            .entry(key.clone())
            .or_insert_with(|| {
                let mut image = crate::art::load_png(&root.join("ui/dsp_mainsel/ring.png")).ok()?;
                let width = image.resolution()[0];
                for (index, pixel) in image.pixels_mut().iter_mut().enumerate() {
                    let x = (index % width) as f32 + 0.5 - 128.0;
                    let y = (index / width) as f32 + 0.5 - 128.0;
                    if (0..gaps).any(|gap| {
                        let (sin, cos) = (gap as f32 * std::f32::consts::TAU / gaps as f32).sin_cos();
                        x * cos + y * sin >= 0.0 && (-x * sin + y * cos).abs() <= 16.0
                    }) {
                        *pixel = Color32::TRANSPARENT;
                    }
                }
                Some(ctx.load_texture(key, image, egui::TextureOptions::LINEAR))
            })
            .clone()
    }

    /// Stable LibWindow frame, following lwdDrawFrame (SLUS-20616 0x1bbe80).
    /// The asymmetric corners have different heights; stretching a generic
    /// nine-slice would distort the lower-left edge and the bottom indicator.
    fn window(&mut self, ctx: &egui::Context, bounds: [f32; 4]) {
        let [x, y, r, b] = bounds;
        // Source rectangles from lwdDispWindowTexture's table at 0x543910.
        let pieces = [
            ([80.0, 56.0, 96.0, 64.0], [x, y + 16.0, x + 16.0, b - 56.0]),
            ([32.0, 56.0, 48.0, 64.0], [r - 16.0, y + 39.0, r, b - 24.0]),
            ([80.0, 40.0, 96.0, 56.0], [x, y, x + 16.0, y + 16.0]),
            ([64.0, 48.0, 72.0, 64.0], [x + 16.0, y, r - 16.0, y + 16.0]),
            ([112.0, 24.0, 128.0, 64.0], [r - 16.0, y, r, y + 39.0]),
            ([96.0, 0.0, 112.0, 56.0], [x, b - 56.0, x + 16.0, b]),
            ([88.0, 0.0, 96.0, 24.0], [x + 16.0, b - 24.0, r - 16.0, b]),
            ([112.0, 0.0, 128.0, 24.0], [r - 16.0, b - 24.0, r, b]),
            ([8.0, 48.0, 64.0, 56.0], [(x + r) * 0.5 - 28.0, b - 12.0, (x + r) * 0.5 + 28.0, b - 4.0]),
        ];
        for ([u, v, r, b], dst) in pieces {
            // Keep bilinear sampling inside the atlas cell when an edge is
            // stretched; adjacent cells include transparent and coloured art.
            self.image(ctx, "ui/scroll/_new_window.png", [u + 0.5, v + 0.5, r - 0.5, b - 0.5], dst, 255);
        }
    }

    fn description(&mut self, ctx: &egui::Context, index: usize) {
        let text = self.text["strings"][index].as_str().unwrap_or("").to_owned();
        let Some(glyphs) = self.text["glyphs"].as_array() else { return };
        let mut sprites = Vec::new();
        let (mut x, mut y) = (32.0, 320.0);
        for c in text.chars() {
            let Some((i, glyph)) = glyphs.iter().enumerate().find(|(_, g)| g["char"].as_str().is_some_and(|s| s.starts_with(c))) else { continue };
            let left = glyph["m"][0].as_f64().unwrap_or(0.0) as f32;
            let right = glyph["m"][1].as_f64().unwrap_or(0.0) as f32;
            let blank = left == 15.0 && right == 15.0;
            // lwdGetKerningFontWidth: one pixel tracking; the US full-width
            // space is half the cell advance minus four. Verified from the
            // live font's +0x60/+0x78/+0x84 fields (20/20/1).
            let advance = if blank { 6.0 } else { (21.0 - left - right).max(4.0) };
            if x + advance > 480.0 {
                x = 32.0;
                y += 22.0;
            }
            let (u, v) = ((i % 11 * 22) as f32, (i / 11 * 24) as f32);
            if !blank {
                sprites.push(([u, v, u + 20.0, v + 22.0], [x - left, y, x - left + 20.0, y + 22.0]));
            }
            x += advance;
        }
        for (src, dst) in sprites {
            self.image_tint(ctx, "ui/text/lc_mainsel.png", src, dst, Color32::BLACK);
        }
    }

    /// Arcade's two LibWindow dialogs. Positions are from pause_def_data and
    /// pause_exit_data (0x54c600/0x54c690), checked against the running game.
    pub fn draw_pause(&mut self, ctx: &egui::Context, pause: vf4::pause::Pause) {
        use kumite_game::virtua_fighter::vf4::pause::{Destination, Pause};
        if pause == Pause::Closed {
            return;
        }
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(screen, 0.0, Color32::from_black_alpha(160));
        let (y, height, heading, rows, selected, extra_width) = match pause {
            Pause::Menu { versus: false, .. } => (164.0, 120.0, 0, vec![1], 0, 0.0),
            Pause::Menu { versus: true, selected } => (153.0, 142.0, 0, vec![8, 1], selected, 0.0),
            Pause::Confirm { destination, yes, .. } => {
                (153.0, 142.0, if destination == Destination::MainMenu { 4 } else { 9 }, vec![5, 6], usize::from(!yes), if destination == Destination::MainMenu { 0.0 } else { 30.0 })
            }
            Pause::Closed => unreachable!(),
        };
        painter.rect_filled(Rect::from_min_max(at(78.0 - extra_width, y + 8.0), at(434.0 + extra_width, y + height - 20.0)), 0.0, Color32::from_rgba_unmultiplied(0, 190, 190, 215));
        self.window(ctx, [66.0 - extra_width, y, 446.0 + extra_width, y + height]);
        painter.rect_filled(Rect::from_min_max(at(74.0 - extra_width, y + 52.0), at(438.0 + extra_width, y + 55.0)), 0.0, Color32::BLACK);
        self.pause_line(ctx, heading, y + 16.0, Color32::BLACK);
        for (i, row) in rows.into_iter().enumerate() {
            let line_y = y + 60.0 + i as f32 * 22.0;
            if i == selected {
                // lwd's cursor has two narrow bars and one broad bar at each end.
                for (l, r) in [(82.0, 84.0), (86.0, 88.0), (91.0, 96.0), (98.0, 414.0), (416.0, 421.0), (424.0, 426.0), (428.0, 430.0)] {
                    let l = l + if l < 256.0 { -extra_width } else { extra_width };
                    let r = r + if r < 256.0 { -extra_width } else { extra_width };
                    painter.rect_filled(Rect::from_min_max(at(l, line_y), at(r, line_y + 24.0)), 0.0, Color32::BLACK);
                }
            }
            self.pause_line(ctx, row, line_y, if i == selected { Color32::WHITE } else { Color32::BLACK });
        }
    }

    /// The native exercise window, move list and demonstrations. Text lookup
    /// follows CMTR's name order; the practice list follows its record order.
    pub fn draw_command(&mut self, ctx: &egui::Context, training: &vf4::command::Training, count_plate: Option<(u8, [f32; 2])>) {
        use kumite_game::virtua_fighter::vf4::command::{bank, Page};
        let font = format!("waza_str_{}", bank(training.character).unwrap_or("aki"));
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        let painter = ctx.layer_painter(egui::LayerId::background());
        let panel = |bounds: [f32; 4]| {
            painter.rect_filled(Rect::from_min_max(at(bounds[0] + 8.0, bounds[1] + 8.0), at(bounds[2] - 8.0, bounds[3] - 20.0)), 0.0, Color32::from_black_alpha(128));
        };
        let text_index = training.commands.text_index(training.current().id);
        let wide = text_index.is_some_and(|index| {
            let data = self.font_data(&font);
            let name = data["strings"][index].as_str().unwrap_or_default();
            // Retail strlen counts the original Shift-JIS bytes.
            let long_name = name.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>() > 32;
            let command = data["strings"][index + 1].as_str().unwrap_or_default().to_owned();
            long_name || command.contains("<BR>") || self.font_width(&font, &command) > 224.0
        });
        let center = if wide { 256.0 } else { 160.0 };
        let bounds = [16.0, 16.0, if wide { 496.0 } else { 304.0 }, 132.0];
        panel(bounds);
        self.window(ctx, bounds);
        if let Some(index) = text_index {
            self.font_line(ctx, &font, index, [center, 30.0], 0.5, Color32::WHITE);
            painter.rect_filled(Rect::from_min_max(at(25.0, 58.0), at(bounds[2] - 9.0, 60.0)), 0.0, Color32::WHITE);
            self.font_line(ctx, &font, index + 1, [center, 68.0], 0.5, Color32::WHITE);
        }
        if training.success_frames > 0 {
            // cmtrOKEfcCtrl: five-frame sine ease from 2.5x, ten-frame
            // hold, twenty-frame fade. UV group 0 sprite 26 (0x543c60).
            let age = 35 - training.success_frames.min(35);
            let (scale, alpha) = if age < 5 {
                let t = (age as f32 / 5.0 * std::f32::consts::FRAC_PI_2).sin();
                (2.5 - 1.5 * t, (255.0 * t) as u8)
            } else if age < 15 {
                (1.0, 255)
            } else {
                (1.0, (255 * (35 - age) / 20) as u8)
            };
            let (w, h) = (128.0 * scale, 48.0 * scale);
            self.image(ctx, "ui/scroll/_tra_com_pkg.png", [128.0, 0.0, 240.0, 48.0], [center + 10.0 - w * 0.5, 56.0 - h * 0.5, center + 10.0 + w * 0.5, 56.0 + h * 0.5], alpha);
        }
        let touch = cfg!(target_os = "android");
        let help = match (training.page, touch) {
            (Page::Practice, true) => "START: MENU",
            (Page::Demo, true) => "LEFT / RIGHT: PREV / NEXT    P / G / START: BACK",
            (Page::List, true) => "P: DEMO   G: BACK   START: EXIT",
            (_, true) => "P: OK   G: BACK   START: EXIT",
            (Page::Practice, false) => "ENTER: MENU",
            (Page::Demo, false) => "LEFT / L2: PREV    RIGHT / R2: NEXT    K / J / ENTER: BACK",
            (Page::List, false) => "K: DEMO   J: BACK   ENTER: EXIT",
            (_, false) => "K: OK   J: BACK   ENTER: EXIT",
        };
        if let Some((count, [x, y])) = count_plate {
            // lttsDispCountOnHead uses the same end caps and digit strip
            // as the Free Training damage meter, with a shorter middle.
            let atlas = "ui/scroll/_tra_free.png";
            for (u, dx, width) in [(208.0, 2.0, 16.0), (224.0, 8.0, 34.0), (240.0, 32.0, 16.0)] {
                self.image(ctx, atlas, [u, 0.0, u + 16.0, 24.0], [x + dx, y, x + dx + width, y + 24.0], 255);
            }
            let u = f32::from(count) * 16.0;
            self.image(ctx, atlas, [u, 0.0, u + 16.0, 16.0], [x + 20.0, y + 5.0, x + 36.0, y + 21.0], 255);
        }
        if training.show_countdown_help() {
            let bounds = [16.0, 332.0, 496.0, 412.0];
            panel(bounds);
            self.window(ctx, bounds);
            self.font_line(ctx, "trn_command", 36, [32.0, 346.0], 0.0, Color32::WHITE);
        }
        if training.page == Page::Demo {
            self.image(ctx, "ui/scroll/_tra_free.png", [0.0, 32.0, 112.0, 48.0], [200.0, 200.0, 312.0, 216.0], 255);
        }
        if matches!(training.page, Page::Practice | Page::Demo) {
            self.draw_training_input(ctx, training.input_display, &training.input_history, false);
        }
        if training.page == Page::List {
            let bounds = [16.0, 144.0, 496.0, 400.0];
            panel(bounds);
            self.window(ctx, bounds);
            let first = training.exercise.saturating_sub(1).min(training.commands.entries.len().saturating_sub(3));
            for (row, exercise) in training.commands.entries.iter().enumerate().skip(first).take(3) {
                let y = 160.0 + (row - first) as f32 * 68.0;
                let chosen = row == training.exercise;
                if chosen {
                    painter.rect_filled(Rect::from_min_max(at(28.0, y), at(484.0, y + 48.0)), 0.0, Color32::from_white_alpha(170));
                }
                if let Some(index) = training.commands.text_index(exercise.id) {
                    let tint = if chosen { Color32::BLACK } else { Color32::WHITE };
                    self.font_line(ctx, &font, index, [64.0, y], 0.0, tint);
                    self.font_line(ctx, &font, index + 1, [470.0, y + 24.0], 1.0, tint);
                }
                if training.cleared(row) {
                    self.image(ctx, "ui/scroll/_tra_com_pkg.png", [48.0, 48.0, 80.0, 72.0], [28.0, y, 60.0, y + 24.0], 255);
                }
            }
        } else if training.page == Page::Menu {
            let bounds = [16.0, 144.0, 384.0, 310.0];
            panel(bounds);
            self.window(ctx, bounds);
            for (row, index) in [12, 9, 11, 13, 14].into_iter().enumerate() {
                let y = 160.0 + row as f32 * 22.0;
                let tint = if row == training.selected { Color32::BLACK } else { Color32::WHITE };
                if row == training.selected {
                    painter.rect_filled(Rect::from_min_max(at(28.0, y), at(372.0, y + 24.0)), 0.0, Color32::from_white_alpha(170));
                }
                self.font_line(ctx, "trn_command", index, [32.0, y], 0.0, tint);
                if row == 1 {
                    self.font_line(ctx, "trn_command", 1 + training.input_display as usize, [356.0, y], 1.0, tint);
                }
                if row == 2 {
                    self.font_line(ctx, "trn_command", if training.locked { 8 } else { 7 }, [356.0, y], 1.0, tint);
                }
                if matches!(row, 1 | 2) {
                    for (edge, sign) in [(280.0, -1.0), (376.0, 1.0)] {
                        painter.add(egui::Shape::convex_polygon(vec![at(edge, y + 12.0), at(edge - sign * 7.0, y + 3.0), at(edge - sign * 7.0, y + 21.0)], Color32::WHITE, egui::Stroke::NONE));
                    }
                }
            }
            let bounds = [16.0, 320.0, 384.0, 400.0];
            panel(bounds);
            self.window(ctx, bounds);
            let help = [24, 25, 27, 28, 29][training.selected.min(4)];
            self.font_line(ctx, "trn_command", help, [32.0, 336.0], 0.0, Color32::WHITE);
        } else if matches!(training.page, Page::CharacterSelect | Page::MainMenu) {
            let bounds = [16.0, 144.0, 496.0, 288.0];
            panel(bounds);
            self.window(ctx, bounds);
            let base = if training.page == Page::CharacterSelect { 16 } else { 20 };
            self.font_line(ctx, "trn_command", base, [256.0, 160.0], 0.5, Color32::WHITE);
            for row in 0..2 {
                let y = 204.0 + row as f32 * 22.0;
                if row == training.selected {
                    painter.rect_filled(Rect::from_min_max(at(28.0, y), at(484.0, y + 24.0)), 0.0, Color32::from_white_alpha(170));
                }
                self.font_line(ctx, "trn_command", base + 2 + row, [256.0, y], 0.5, if row == training.selected { Color32::BLACK } else { Color32::WHITE });
            }
        }
        painter.rect_filled(Rect::from_min_max(at(0.0, 412.0), at(512.0, 448.0)), 0.0, Color32::from_black_alpha(128));
        // The retail atlas contains only characters used by its own strings;
        // keyboard help (notably J and /) cannot be drawn with that subset.
        painter.text(at(486.0, 420.0), egui::Align2::RIGHT_TOP, help, egui::FontId::proportional(screen.height() * 12.0 / 448.0), Color32::WHITE);
    }

    pub fn draw_training(&mut self, ctx: &egui::Context, training: &vf4::training::Training) {
        use kumite_game::virtua_fighter::vf4::training::Page;
        if !training.active() {
            self.draw_training_input(ctx, training.input_display, &training.input_history, true);
            self.draw_training_record_status(ctx, &training.recorder);
            return;
        }
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        let painter = ctx.layer_painter(egui::LayerId::background());
        self.training_window(ctx, training, Page::Root, training.root_selected);
        if training.page != Page::Root {
            painter.rect_filled(Rect::from_min_max(at(22.0, 22.0), at(340.0, 286.0)), 0.0, Color32::from_black_alpha(110));
            let page = if training.page == Page::Files {
                if training.root_selected == 7 {
                    Page::RecordLoad
                } else {
                    Page::RecordSave
                }
            } else {
                training.page
            };
            self.training_window(ctx, training, page, training.selected);
        }
        if !matches!(training.page, Page::Display | Page::RecordConfirm | Page::PlaybackConfirm) {
            painter.rect_filled(Rect::from_min_max(at(30.0, 305.0), at(486.0, 387.0)), 0.0, Color32::from_black_alpha(128));
            self.window(ctx, [22.0, 297.0, 494.0, 407.0]);
            let mut text = self.training_text["strings"][training.help()].as_str().unwrap_or("").to_owned();
            if matches!(training.page, Page::Record | Page::Playback | Page::PlaybackSettings | Page::RecordSave | Page::RecordLoad)
                && training.selected < 5
                && let Some(clip) = training.recorder.slots[training.selected].as_ref().filter(|c| c.valid())
            {
                let name = self.training_text["strings"][252 + clip.character].as_str().unwrap_or("");
                text = format!("Action {} {}", training.selected + 1, name);
                if !training.slot_comments[training.selected].is_empty() {
                    text.push_str("<BR>");
                    text.push_str(&training.slot_comments[training.selected]);
                }
            }
            self.training_text_at(ctx, &text, [38.0, 313.0], 0.0, Color32::WHITE);
        }
        painter.rect_filled(Rect::from_min_max(at(0.0, 410.0), at(512.0, 448.0)), 0.0, Color32::from_black_alpha(150));
        painter.text(
            at(486.0, 420.0),
            egui::Align2::RIGHT_TOP,
            if cfg!(target_os = "android") { "P / K: OK    G: BACK    START: EXIT" } else { "K / L: OK    J: BACK    ENTER: EXIT" },
            egui::FontId::proportional(screen.height() * 12.0 / 448.0),
            Color32::WHITE,
        );
        if training.page == Page::Files {
            self.draw_action_files(ctx, &training.files);
        }
    }

    fn training_window(&mut self, ctx: &egui::Context, training: &vf4::training::Training, page: vf4::training::Page, selected: usize) {
        use kumite_game::virtua_fighter::vf4::training::Page;
        let def = &self.training_windows[page.key()];
        let n = |key: &str, i: usize| def[key][i].as_f64().unwrap_or(0.0) as f32;
        let (mut x, y, w, h) = (n("origin", 0), n("origin", 1), n("size", 0) + 32.0, n("size", 1) + 33.0);
        if def["centered"].as_bool().unwrap_or(false) {
            x -= w * 0.5;
        }
        let rows = def["rows"].as_array().cloned().unwrap_or_default();
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(Rect::from_min_max(at(x + 8.0, y + 8.0), at(x + w - 8.0, y + h - 20.0)), 0.0, Color32::from_black_alpha(128));
        self.window(ctx, [x, y, x + w, y + h]);
        let mut item = 0;
        for (i, row) in rows.iter().enumerate() {
            let text_id = row["text"].as_u64().unwrap_or(0) as usize;
            let line_y = y + 16.0 + i as f32 * 22.0;
            if text_id == 1 {
                painter.rect_filled(Rect::from_min_max(at(x + 10.0, line_y + 2.0), at(x + w - 10.0, line_y + 4.0)), 0.0, Color32::WHITE);
                continue;
            }
            let selectable = row["kind"] != "text";
            let enabled = !selectable || training.enabled(page, item);
            let chosen = selectable && item == selected;
            if chosen {
                painter.rect_filled(Rect::from_min_max(at(x + 12.0, line_y), at(x + w - 12.0, line_y + 24.0)), 0.0, Color32::from_white_alpha(170));
            }
            let text = self.training_text["strings"][text_id].as_str().unwrap_or("").to_owned();
            let tint = if !enabled {
                Color32::from_gray(105)
            } else if chosen {
                Color32::BLACK
            } else if text.contains("<COL_R>") {
                Color32::from_rgb(255, 128, 64)
            } else {
                Color32::WHITE
            };
            let centered = text.contains("<ALN_C>");
            self.training_text_at(ctx, &text, [if centered { x + w * 0.5 } else { x + 16.0 }, line_y], if centered { 0.5 } else { 0.0 }, tint);
            if page == Page::PlaybackSettings && selectable && item < 5 {
                let weight = training.recorder.weights[item];
                let value = format!("{weight:3}%").chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" ");
                self.training_text_at(ctx, &value, [x + w - 32.0, line_y], 1.0, if enabled { Color32::WHITE } else { Color32::from_gray(105) });
                for (edge, sign, visible) in [(x + w - 118.0, -1.0, weight > 0), (x + w - 18.0, 1.0, weight < 100)] {
                    if visible {
                        let points = vec![at(edge, line_y + 12.0), at(edge - sign * 7.0, line_y + 3.0), at(edge - sign * 7.0, line_y + 21.0)];
                        painter.add(egui::Shape::convex_polygon(points, Color32::WHITE, egui::Stroke::NONE));
                    }
                }
            }
            if matches!(page, Page::Cpu | Page::Display) && row["kind"] == "choice" {
                let choice = if page == Page::Display {
                    if item == 0 {
                        training.input_display as usize
                    } else {
                        0
                    }
                } else if item == 0 {
                    training.state
                } else {
                    training.reaction
                };
                let id = row["choices"][choice].as_u64().unwrap_or(0) as usize;
                let value = self.training_text["strings"][id].as_str().unwrap_or("").to_owned();
                let right = x + w - 18.0;
                self.training_text_at(ctx, &value, [right - 57.0, line_y], 0.5, tint);
                for (edge, sign) in [(right - 115.0, -1.0), (right, 1.0)] {
                    let points = vec![at(edge, line_y + 12.0), at(edge - sign * 7.0, line_y + 3.0), at(edge - sign * 7.0, line_y + 21.0)];
                    painter.add(egui::Shape::convex_polygon(points, if enabled { Color32::WHITE } else { Color32::from_gray(105) }, egui::Stroke::NONE));
                }
            }
            if selectable {
                item += 1;
            }
        }
    }

    fn training_text_at(&mut self, ctx: &egui::Context, text: &str, origin: [f32; 2], align: f32, tint: Color32) {
        self.font_text_at(ctx, "trn_free", text, origin, align, tint);
    }

    fn font_data(&mut self, font: &str) -> &Value {
        self.sets
            .entry(format!("text/{font}"))
            .or_insert_with(|| kumite_fs::read(&self.root.join(format!("ui/text/{font}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default())
    }

    fn font_line(&mut self, ctx: &egui::Context, font: &str, index: usize, origin: [f32; 2], align: f32, tint: Color32) {
        let text = self.font_data(font)["strings"][index].as_str().unwrap_or_default().to_owned();
        self.font_text_at(ctx, font, &text, origin, align, tint);
    }

    fn font_width(&mut self, font: &str, text: &str) -> f32 {
        self.font_data(font);
        let Some(glyphs) = self.sets[&format!("text/{font}")]["glyphs"].as_array() else { return 0.0 };
        let mut width = 0.0;
        let mut longest: f32 = 0.0;
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '<' {
                let tag: String = chars.by_ref().take_while(|&c| c != '>').collect();
                if tag == "BR" {
                    longest = longest.max(width);
                    width = 0.0;
                }
                if let Some(command) = tag.strip_prefix("CMD_") {
                    width += command.chars().map(|key| self.command_icon_advance(key)).sum::<f32>();
                }
                continue;
            }
            let c = match c {
                ' ' => '\u{3000}',
                '!'..='~' => char::from_u32(c as u32 + 0xfee0).unwrap_or(c),
                c => c,
            };
            if let Some(g) = glyphs.iter().find(|g| g["char"].as_str().is_some_and(|s| s.starts_with(c))) {
                let left = g["m"][0].as_f64().unwrap_or(0.0) as f32;
                let right = g["m"][1].as_f64().unwrap_or(0.0) as f32;
                width += if left == 15.0 && right == 15.0 { 6.0 } else { (21.0 - left - right).max(4.0) };
            }
        }
        longest.max(width)
    }

    fn command_icon_advance(&self, key: char) -> f32 {
        // DrawTagCMD (0x1b8ae0): arrows advance 20 and '+' advances 12.
        // Their atlas sprites include padding and are wider than the advance.
        match key {
            '1'..='4' | '6'..='9' => 20.0,
            '+' => 12.0,
            _ => self.training_icons[key.to_string()][2].as_f64().unwrap_or(0.0) as f32,
        }
    }

    fn font_text_at(&mut self, ctx: &egui::Context, font: &str, text: &str, origin: [f32; 2], align: f32, tint: Color32) {
        self.font_data(font);
        let Some(glyphs) = self.sets[&format!("text/{font}")]["glyphs"].as_array() else { return };
        let atlas = format!("ui/text/{font}.png");
        let mut sprites = Vec::new();
        // The Command Training advice panel spans x=16..496 with 16 px
        // interior margins. Free Training uses its own narrower text area.
        let wrap_at = if font == "trn_command" { 480.0 } else { 474.0 };
        let mut line_widths = Vec::new();
        let (mut x, mut y) = (0.0, 0.0);
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '<' {
                let tag: String = chars.by_ref().take_while(|&c| c != '>').collect();
                if tag == "BR" {
                    line_widths.push(x);
                    x = 0.0;
                    y += 22.0;
                } else if let Some(command) = tag.strip_prefix("CMD_") {
                    for key in command.chars() {
                        let Some(r) = self.training_icons[key.to_string()].as_array() else { continue };
                        if r.len() != 4 {
                            continue;
                        }
                        let r: [f32; 4] = std::array::from_fn(|i| r[i].as_f64().unwrap_or(0.0) as f32);
                        let advance = self.command_icon_advance(key);
                        if align == 0.0 && x + advance > wrap_at - origin[0] {
                            line_widths.push(x);
                            x = 0.0;
                            y += 22.0;
                        }
                        let padding = if key == '+' {
                            4.0
                        } else if key.is_ascii_digit() {
                            2.0
                        } else {
                            0.0
                        };
                        sprites.push(("ui/scroll/_tra_com_pkg.png", [r[0], r[1], r[0] + r[2], r[1] + r[3]], x - padding, y, r[2], r[3], Color32::WHITE));
                        x += advance;
                    }
                }
                continue;
            }
            let c = match c {
                ' ' => '\u{3000}',
                '!'..='~' => char::from_u32(c as u32 + 0xfee0).unwrap_or(c),
                c => c,
            };
            let Some((i, g)) = glyphs.iter().enumerate().find(|(_, g)| g["char"].as_str().is_some_and(|s| s.starts_with(c))) else { continue };
            let left = g["m"][0].as_f64().unwrap_or(0.0) as f32;
            let right = g["m"][1].as_f64().unwrap_or(0.0) as f32;
            let blank = left == 15.0 && right == 15.0;
            let advance = if blank { 6.0 } else { (21.0 - left - right).max(4.0) };
            if align == 0.0 && x + advance > wrap_at - origin[0] {
                line_widths.push(x);
                x = 0.0;
                y += 22.0;
                if blank {
                    continue;
                }
            }
            if !blank {
                let (u, v) = ((i % 11 * 22) as f32, (i / 11 * 24) as f32);
                sprites.push((atlas.as_str(), [u, v, u + 20.0, v + 22.0], x - left, y, 20.0, 22.0, tint));
            }
            x += advance;
        }
        line_widths.push(x);
        for (path, src, dx, dy, w, h, color) in sprites {
            let width = line_widths.get((dy / 22.0) as usize).copied().unwrap_or(x);
            let left = origin[0] + dx - width * align;
            self.image_tint(ctx, path, src, [left, origin[1] + dy, left + w, origin[1] + dy + h], color);
        }
    }

    fn pause_line(&mut self, ctx: &egui::Context, index: usize, y: f32, tint: Color32) {
        let text = self.pause_text["strings"][index].as_str().unwrap_or("").trim_start_matches("<ALN_C>").to_owned();
        self.pause_text_at(ctx, &text, [256.0, y], tint);
    }

    fn pause_text_at(&mut self, ctx: &egui::Context, text: &str, center: [f32; 2], tint: Color32) {
        let Some(glyphs) = self.pause_text["glyphs"].as_array() else { return };
        let mut sprites = Vec::new();
        let mut x = 0.0;
        for c in text.chars().map(|c| match c {
            ' ' => '\u{3000}',
            '!'..='~' => char::from_u32(c as u32 + 0xfee0).unwrap_or(c),
            c => c,
        }) {
            let Some((i, g)) = glyphs.iter().enumerate().find(|(_, g)| g["char"].as_str().is_some_and(|s| s.starts_with(c))) else { continue };
            let left = g["m"][0].as_f64().unwrap_or(0.0) as f32;
            let right = g["m"][1].as_f64().unwrap_or(0.0) as f32;
            let blank = left == 15.0 && right == 15.0;
            if !blank {
                let (u, v) = ((i % 11 * 22) as f32, (i / 11 * 24) as f32);
                sprites.push(([u, v, u + 20.0, v + 22.0], x - left));
            }
            x += if blank { 6.0 } else { (21.0 - left - right).max(4.0) };
        }
        for (src, dx) in sprites {
            let left = center[0] - x * 0.5 + dx;
            self.image_tint(ctx, "ui/text/pause.png", src, [left, center[1], left + 20.0, center[1] + 22.0], tint);
        }
    }

    pub fn draw_vs_result(&mut self, ctx: &egui::Context, result: &vf4::versus::Versus) {
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(screen, 0.0, Color32::from_black_alpha(192));
        painter.rect_filled(Rect::from_min_max(at(62.0, 122.0), at(450.0, 286.0)), 0.0, Color32::from_rgba_unmultiplied(0, 190, 190, 215));
        self.window(ctx, [50.0, 112.0, 462.0, 306.0]);
        self.pause_line(ctx, 29, 152.0, Color32::BLACK);
        self.pause_line(ctx, 30, 174.0, Color32::BLACK);
        for (i, x) in [120.0, 408.0].into_iter().enumerate() {
            self.pause_text_at(ctx, &format!("{} P", i + 1), [x, 130.0], Color32::BLACK);
            self.pause_text_at(ctx, &result.wins[i].min(9999).to_string(), [x, 152.0], Color32::BLACK);
            self.pause_text_at(ctx, &format!("{}%", result.percentages()[i]), [x, 174.0], Color32::BLACK);
        }
        painter.rect_filled(Rect::from_min_max(at(58.0, 206.0), at(454.0, 209.0)), 0.0, Color32::BLACK);
        for (i, row) in [7, 8, 1].into_iter().enumerate() {
            let y = 214.0 + i as f32 * 22.0;
            if i == result.selected {
                for (l, r) in [(66.0, 68.0), (70.0, 72.0), (75.0, 80.0), (82.0, 430.0), (432.0, 437.0), (440.0, 442.0), (444.0, 446.0)] {
                    painter.rect_filled(Rect::from_min_max(at(l, y), at(r, y + 24.0)), 0.0, Color32::BLACK);
                }
            }
            self.pause_line(ctx, row, y, if i == result.selected { Color32::WHITE } else { Color32::BLACK });
        }
    }

    pub fn record_vs(&mut self, characters: [&str; 2], profiles: [usize; 2], winner: Option<usize>) {
        // Command Training may have saved progress since this menu loaded.
        self.records = crate::save::Records::load(&[], &[]);
        self.records.vf4.finish(characters, profiles, winner);
        self.records.save();
        if let Some(error) = crate::save::take_failure() {
            self.notice = Some(error);
        }
    }

    fn personal_panel(&mut self, ctx: &egui::Context, side: usize, id: usize, character: &str, profile: usize) {
        // PlayerInfoRequest changes each cel's dimensions, not its origin.
        // Scaling about the screen centre would push the panel off-screen.
        let Some(data) = self.sets.get("dsp_selector") else { return };
        let mut sprites = Vec::new();
        for part in 0..5 {
            let scale = match part {
                0 => [5.4, 11.0],
                1 => [1.0, 9.0],
                _ => [1.0; 2],
            };
            for (file, src, mut dst) in cels(data, &data["layouts"][0], side * 5 + part, [0.0, 32.0 - 224.0]) {
                dst[2] = dst[0] + (dst[2] - dst[0]) * scale[0];
                dst[3] = dst[1] + (dst[3] - dst[1]) * scale[1];
                sprites.push((file, src, dst));
            }
        }
        for (file, src, dst) in sprites {
            self.image(ctx, &file, src, dst, 255);
        }
        let record = self.records.vf4.get(profile, character);
        let base = if side == 0 { 0.0 } else { 301.0 };
        let name = self.personal_text["strings"][21 + id].as_str().unwrap_or(character).to_owned();
        self.personal_label(ctx, &format!("{name}-{}P", profile + 1), [if side == 0 { 10.0 } else { 271.0 }, 48.0], 0.0, Color32::WHITE);
        let rank = self.personal_text["strings"][208 + usize::from(record.rank.min(32))].as_str().unwrap_or("").to_owned();
        self.personal_label(ctx, &rank, [if side == 0 { 240.0 } else { 501.0 }, 75.0], 1.0, Color32::WHITE);
        for (count, end) in [(record.wins, if side == 0 { 160.0 } else { 142.0 }), (record.losses, if side == 0 { 210.0 } else { 192.0 })] {
            let text = count.min(99_999).to_string();
            self.ascii(ctx, &text, [base + end - (text.len() - 1) as f32 * 8.0, 100.0]);
        }
        let ratio = record.percentage();
        let end = base + if side == 0 { 122.0 } else { 83.0 };
        if let Some((integer, fraction)) = ratio.split_once('.') {
            self.ascii(ctx, integer, [end - if integer.len() == 1 { 26.0 } else { 34.0 }, 80.0]);
            self.ascii(ctx, ".", [end - 18.0, 84.0]);
            self.ascii(ctx, fraction, [end - 10.0, 80.0]);
        } else {
            self.ascii(ctx, &ratio, [end - 25.0, 80.0]);
        }
    }

    /// Evolution Ascii_FontType(2), Ascii_MinWidth(8), used for selector
    /// statistics. The 8x16 cells are the first three rows of _asc_font.
    fn ascii(&mut self, ctx: &egui::Context, text: &str, at: [f32; 2]) {
        for (i, c) in text.bytes().filter(|c| (32..128).contains(c)).enumerate() {
            let code = usize::from(c - 32);
            let (u, v) = ((code % 32 * 8) as f32, (code / 32 * 16) as f32);
            let x = at[0] + i as f32 * 8.0;
            self.image(ctx, "ui/scroll/_asc_font.png", [u, v + 1.0, u + 9.0, v + 17.0], [x, at[1] + 1.0, x + 8.0, at[1] + 16.0], 255);
        }
    }

    fn personal_label(&mut self, ctx: &egui::Context, text: &str, at: [f32; 2], align: f32, tint: Color32) {
        let Some(glyphs) = self.personal_text["glyphs"].as_array() else { return };
        let mut sprites = Vec::new();
        let mut width = 0.0;
        for c in text.chars().map(|c| match c {
            ' ' => '\u{3000}',
            '!'..='~' => char::from_u32(c as u32 + 0xfee0).unwrap_or(c),
            c => c,
        }) {
            let Some((i, g)) = glyphs.iter().enumerate().find(|(_, g)| g["char"].as_str().is_some_and(|s| s.starts_with(c))) else { continue };
            let left = g["m"][0].as_f64().unwrap_or(0.0) as f32;
            let trailing = g["m"][1].as_f64().unwrap_or(0.0) as f32;
            let blank = left == 15.0 && trailing == 15.0;
            if !blank {
                let (u, v) = ((i % 11 * 22) as f32, (i / 11 * 24) as f32);
                sprites.push(([u, v, u + 20.0, v + 22.0], width - left));
            }
            width += if blank { 6.0 } else { (21.0 - left - trailing).max(4.0) };
        }
        for (src, dx) in sprites {
            let x = at[0] + dx - width * align;
            self.image_tint(ctx, "ui/text/uf_message.png", src, [x, at[1], x + 20.0, at[1] + 22.0], tint);
        }
    }

    fn draw_selection(&mut self, ctx: &egui::Context) {
        let Some(s) = self.selection.clone() else { return };
        let slot = s.slots[s.side.min(1)];
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(ctx.content_rect(), 0.0, Color32::BLACK);
        painter.rect_filled(crate::art::Screen::fit(ctx.content_rect()).rect, 0.0, Color32::WHITE);
        let now = ctx.input(|i| i.time);
        let elapsed = (now - *self.selection_started.get_or_insert(now)).max(0.0);
        if let Some(frames) = self.sky["frames"].as_array().filter(|v| !v.is_empty()) {
            let index = (elapsed * self.sky["fps"].as_f64().unwrap_or(30.0)) as usize % frames.len();
            if let Some(file) = frames[index].as_str().map(str::to_owned) {
                self.image(ctx, &file, [0.0, 0.0, 256.0, 128.0], [0.0, 0.0, 512.0, 256.0], 255);
            }
        }
        let set = "dsp_selector";
        // Console_Selector's sky grid: four columns of 128x64 tiles,
        // opacity 0.5, followed by the stretched white horizon gradient.
        for x in 0..4 {
            for y in 0..5 {
                self.set_frame_style(ctx, set, (Some(4), 0), [x as f32 * 128.0, -(y as f32) * 64.0], [1.0; 2], Color32::from_white_alpha(128));
            }
        }
        self.set_frame_style(ctx, set, (Some(4), 6), [0.0; 2], [4.0, 1.6], Color32::WHITE);
        if s.action != 6 {
            self.set_frame(ctx, set, Some(4), 1, [0.0, 0.0]);
        }
        const ART: [&str; 16] = ["aki", "pai", "lau", "wol", "jef", "kag", "van", "goh", "sar", "jac", "shu", "lio", "aoi", "lei", "bra", "dur"];
        const IDS: [usize; 16] = [0, 5, 2, 9, 4, 7, 12, 14, 1, 6, 3, 8, 10, 11, 15, 13];
        if s.action == 6 {
            for side in 0..2 {
                let slot = s.slots[side];
                let entry = self.selector["characters"][IDS[slot]].clone();
                let costume = usize::from(side == 1 && s.slots[0] == s.slots[1]);
                let appearance = costume ^ entry["appearance_xor"].as_u64().unwrap_or(0) as usize;
                let set = format!("sel_cha/sel_cha_{}_{}p", ART[slot], appearance + 1);
                let scale = [if side == 0 { 0.75 } else { -0.75 }, 0.75];
                for (part, frame, base) in [("figure", 1, [if side == 0 { 176.0 } else { 344.0 }, 220.5]), ("portrait", 0, [if side == 0 { 80.0 } else { 440.0 }, 299.0])] {
                    if frame == 1 && s.ready[side] {
                        continue;
                    }
                    let d = &entry["versus"][side][costume][part];
                    let at = [base[0] + d[0].as_f64().unwrap_or(0.0) as f32 - 256.0, base[1] + d[1].as_f64().unwrap_or(0.0) as f32 - 224.0];
                    self.set_frame_style(ctx, &set, (None, frame), at, scale, Color32::WHITE);
                }
                for (line, y) in [243.88, 273.91].into_iter().enumerate() {
                    if let Some(frame) = entry["name_frames"][line].as_u64() {
                        self.set_frame(ctx, "dsp_selector", Some(6), frame as usize, [if side == 0 { 183.2 - 256.0 } else { 329.0 - 256.0 }, y - 224.0]);
                    }
                }
                self.set_frame(ctx, "dsp_selector", Some(5), if side == 0 { 1 } else { 3 }, [0.0; 2]);
            }
            self.set_frame(ctx, "dsp_selector", Some(4), 5, [0.0; 2]);
            for side in 0..2 {
                self.personal_panel(ctx, side, IDS[s.slots[side]], vf4::menu::ROSTER[s.slots[side]], self.profiles.selected(side, s.slots[side]));
            }
        } else {
            let entry = self.selector["characters"][IDS[slot]].clone();
            let placement = |part: &str, fallback: [f32; 2]| -> [f32; 2] {
                let base = &self.selector[format!("{part}_base")];
                let delta = &entry["costumes"][0][part];
                std::array::from_fn(|i| match (base[i].as_f64(), delta[i].as_f64()) {
                    (Some(b), Some(d)) => (b + d) as f32 - [256.0, 224.0][i],
                    _ => fallback[i],
                })
            };
            let figure = placement("figure", [168.0, -64.0]);
            let portrait = placement("portrait", [48.0, 64.0]);
            // Profile, large portrait and full-body picture come from the original
            // selector atlases; no fight models need loading while browsing them.
            self.set_frame(ctx, &format!("sel_cha/sel_cha_{}_1p", ART[slot]), None, 1, figure);
            self.set_frame(ctx, &format!("sel_cha/sel_cha_{}_1p", ART[slot]), None, 0, portrait);
            const PROFILE: [usize; 15] = [0, 10, 7, 14, 5, 6, 13, 3, 11, 4, 12, 9, 1, 8, 2];
            // (Dural: no profile, her name one line)
            if let Some(frame) = entry["profile_frame"].as_u64().map(|v| v as usize).or(PROFILE.get(slot).copied()) {
                self.set_frame(ctx, set, Some(1), frame, [0.0, 0.0]);
            }
            self.set_frame(ctx, set, Some(1), 15, [0.0, 0.0]);
            // Character-name frames from the Evolution table at 0x446960.
            const NAMES: [usize; 15] = [0, 21, 15, 29, 11, 13, 27, 7, 23, 9, 25, 19, 2, 17, 4];
            for (line, y) in [243.88, 273.91].into_iter().enumerate() {
                if let Some(frame) = entry["name_frames"][line].as_u64().map(|v| v as usize).or(NAMES.get(slot).map(|n| n + line)) {
                    self.set_frame(ctx, set, Some(6), frame, [183.2 - 256.0, y - 224.0]);
                }
            }
            self.set_frame(ctx, set, Some(5), if s.side == 0 { 1 } else { 3 }, [0.0; 2]);
        }
        self.set_frame(ctx, set, Some(4), 7, [0.0, 0.0]);
        let cell = |me: &mut Self, i: usize| {
            let selected = if s.action == 6 { s.slots.contains(&i) } else { i == slot };
            me.set_frame(ctx, set, Some(10), i + 32, [0.0, 0.0]);
            me.set_frame(ctx, set, Some(10), i + usize::from(selected) * 16, [0.0, 0.0]);
            me.set_frame_style(ctx, set, (Some(11), i), [0.0; 2], [1.0; 2], Color32::from_white_alpha(if selected { 255 } else { 128 }));
        };
        (0..15).for_each(|i| cell(self, i));
        self.set_frame(ctx, set, Some(4), 3, [0.0, 0.0]);
        // Dural is selectable here. Her portrait starts at y=300, covering
        // the bottom of the retail clock. Fit both digits (or infinity)
        // inside the visible part of the dial, centred on x=36.
        let mut timer = |frame, x: f32| {
            self.set_frame_style(ctx, set, (Some(9), frame), [x - 256.0, 272.0 - 224.0], [0.8; 2], Color32::WHITE);
        };
        if let Some(frames) = s.remaining_frames() {
            let seconds = frames / 60;
            timer((seconds / 10) as usize, 16.4);
            timer((seconds % 10) as usize, 30.0);
        } else {
            timer(10, 16.8);
        }
        self.set_frame(ctx, set, Some(4), 2, [0.0, 0.0]);
        // (Dural's cell, under the timer's circle on the PS2 where it stays locked: over it here)
        cell(self, 15);
        self.set_frame(ctx, set, Some(8), 0, [0.0, 0.0]);
        self.set_frame(ctx, set, Some(8), 2, [0.0, 0.0]);
        for side in 0..2 {
            if s.action != 6 && side != s.side {
                continue;
            }
            let slot = s.slots[side];
            let (x, y) = match slot {
                15 => (52.0, 328.0),
                s if s < 7 => (111.0 + s as f32 * 59.0, 328.0),
                s => (52.0 + (s - 7) as f32 * 59.0, 385.0),
            };
            self.set_frame_style(ctx, set, (Some(5), 4), [x - 256.0, y - 224.0], [1.0; 2], if side == 0 { Color32::RED } else { Color32::BLUE });
            self.set_frame(ctx, set, Some(5), if side == 0 { 5 } else { 6 }, [x - 256.0, y - 224.0]);
        }
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        let hint = if cfg!(target_os = "android") {
            "D-PAD: SELECT     P: OK     BACK: CANCEL"
        } else if s.action == 6 {
            "1P: ARROWS + K     2P: F H T G + X     MENU: BACKSPACE / V"
        } else {
            "ARROWS: SELECT     ENTER: OK     ESC: BACK"
        };
        painter.text(at(256.0, 430.0), egui::Align2::CENTER_CENTER, hint, egui::FontId::proportional(screen.height() * 10.0 / 448.0), Color32::WHITE);
        if s.action == 6 {
            for side in 0..2 {
                if let Some(row) = s.menus[side] {
                    self.selector_menu(ctx, &s, side, row);
                }
            }
        }
    }

    fn selector_menu(&mut self, ctx: &egui::Context, selection: &Selection, side: usize, row: usize) {
        let screen = crate::art::Screen::fit(ctx.content_rect()).rect;
        let at = |x, y| pos2(screen.left() + x * screen.width() / 512.0, screen.top() + y * screen.height() / 448.0);
        let x = side as f32 * 256.0;
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(Rect::from_min_max(at(x + 16.0, 64.0), at(x + 240.0, 280.0)), 0.0, Color32::from_rgba_unmultiplied(0, 190, 190, 192));
        self.window(ctx, [x + 8.0, 56.0, x + 248.0, 296.0]);
        painter.rect_filled(Rect::from_min_max(at(x + 16.0, 126.0), at(x + 240.0, 129.0)), 0.0, Color32::BLACK);
        for (i, index) in [130, 129].into_iter().enumerate() {
            let y = 68.0 + i as f32 * 22.0;
            if row == i {
                painter.rect_filled(Rect::from_min_max(at(x + 24.0, y), at(x + 232.0, y + 24.0)), 0.0, Color32::BLACK);
            }
            let text = self.personal_text["strings"][index].as_str().unwrap_or("").to_owned();
            self.personal_label(ctx, &text, [x + 128.0, y], 0.5, if row == i { Color32::WHITE } else { Color32::BLACK });
        }
        const IDS: [usize; 16] = [0, 5, 2, 9, 4, 7, 12, 14, 1, 6, 3, 8, 10, 11, 15, 13];
        let slot = selection.slots[side];
        let name = self.personal_text["strings"][21 + IDS[slot]].as_str().unwrap_or("").to_owned();
        for profile in 0..2 {
            let y = 136.0 + profile as f32 * 22.0;
            self.personal_label(ctx, &format!(":{name}-{}P", profile + 1), [x + 52.0, y], 0.0, Color32::BLACK);
            if self.profiles.selected(side, slot) == profile {
                // optst[18], the IMG_PLYER tag's original colour artwork.
                self.image(ctx, "ui/scroll/wintex_01.png", [176.0, 160.0, 208.0, 184.0], [x + 24.0, y, x + 56.0, y + 24.0], 255);
            }
        }
        for (label, y, icons) in [("OK", 224.0, [0.0, 24.0]), ("CLOSE", 246.0, [48.0, 72.0])] {
            let start = if label == "OK" { 160.0 } else { 124.0 };
            for (i, u) in icons.into_iter().enumerate() {
                let left = x + start + i as f32 * 24.0;
                self.image(ctx, "ui/scroll/_sousa_icon.png", [u, 0.0, u + 24.0, 24.0], [left, y, left + 24.0, y + 24.0], 255);
            }
            self.personal_label(ctx, &format!(":{label}"), [x + 232.0, y], 1.0, Color32::BLACK);
        }
    }

    /// Deterministic screenshot navigation: names separated by '/', e.g. Training/Free.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn select_path(&mut self, path: &str) -> Result<()> {
        let mut steps = path.split('/').peekable();
        while let Some(name) = steps.next() {
            let i = self.menu.rows().position(|e| e.label.eq_ignore_ascii_case(name)).with_context(|| format!("no menu entry {name}"))?;
            self.menu.move_cursor(i as i32 - self.menu.selected() as i32);
            if steps.peek().is_some() {
                self.menu.confirm();
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Selection {
    pub action: u8,
    pub slots: [usize; 2],
    pub side: usize,
    pub ready: [bool; 2],
    pub menus: [Option<usize>; 2],
    started: web_time::Instant,
    paused: std::time::Duration,
    menu_started: Option<web_time::Instant>,
}

impl Selection {
    pub fn new(action: u8) -> Self {
        Self { action, slots: [0, 14], side: 0, ready: [false; 2], menus: [None; 2], started: web_time::Instant::now(), paused: std::time::Duration::ZERO, menu_started: None }
    }

    pub fn select_button(&mut self, side: usize) {
        if self.ready[side] {
            self.ready[side] = false;
        } else {
            self.open_menu(side);
        }
    }

    fn open_menu(&mut self, side: usize) {
        if let Some(menu) = self.menus.get_mut(side) {
            *menu = Some(0);
            self.menu_started.get_or_insert_with(web_time::Instant::now);
        }
    }

    pub fn close_menu(&mut self, side: usize) {
        if let Some(menu) = self.menus.get_mut(side) {
            *menu = None;
        }
        if self.menus == [None; 2]
            && let Some(start) = self.menu_started.take()
        {
            self.paused += start.elapsed();
        }
    }

    pub fn remaining_frames(&self) -> Option<u32> {
        self.remaining_at(web_time::Instant::now())
    }

    fn remaining_at(&self, now: web_time::Instant) -> Option<u32> {
        // SLUS-20616 0x23d804 initializes 0x1734 ticks. CmnSel_TimerDisp
        // uses integer division by 60. Both profile menus share one clock.
        let elapsed = self.menu_started.unwrap_or(now).saturating_duration_since(self.started).saturating_sub(self.paused);
        (self.action <= 4 || self.action == 6).then(|| 5940u32.saturating_sub((elapsed.as_secs_f64() * 60.0) as u32))
    }
}

#[test]
fn selection_clock_matches_ps2_and_freezes_for_either_profile_menu() {
    use std::time::Duration;
    for action in [0, 6] {
        let mut selection = Selection::new(action);
        let start = selection.started;
        assert_eq!(selection.remaining_at(start), Some(5940));
        assert_eq!(selection.remaining_at(start + Duration::from_secs(98)), Some(60));
        assert_eq!(selection.remaining_at(start + Duration::from_secs(99)), Some(0));
        selection.open_menu(0);
        selection.open_menu(1);
        let frozen = selection.remaining_frames();
        selection.close_menu(0);
        assert_eq!(selection.remaining_at(start + Duration::from_secs(101)), frozen);
        selection.close_menu(1);
        assert_eq!(selection.remaining_at(start + selection.paused + Duration::from_secs(99)), Some(0));
    }
    assert_eq!(Selection::new(8).remaining_frames(), None);
}

type Cel = (String, [f32; 4], [f32; 4]);
fn cels(data: &Value, l: &Value, frame: usize, offset: [f32; 2]) -> Vec<Cel> {
    l["frames"][frame]["sprites"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            if s["flags"].as_u64()? & 1 == 0 {
                return None;
            }
            let part = &l["parts"][s["part"].as_u64()? as usize];
            let file = data["images"].as_array()?.iter().find(|i| i["name"] == part["tex"])?["file"].as_str()?.to_owned();
            let mut src = numbers(&s["src"])?;
            let mut d = numbers(&s["dst"])?;
            if d[0] > d[2] {
                d.swap(0, 2);
                src.swap(0, 2);
            }
            if d[1] > d[3] {
                d.swap(1, 3);
                src.swap(1, 3);
            }
            // Atlas cells share borders with unrelated sprites. Sampling their
            // outside half-texels produces seams when the native UI is enlarged.
            for axis in 0..2 {
                let inset = (src[axis + 2] - src[axis]).signum() * 0.5;
                src[axis] += inset;
                src[axis + 2] -= inset;
            }
            Some((file, src, [d[0] + 256.0 + offset[0], d[1] + 224.0 + offset[1], d[2] + 256.0 + offset[0], d[3] + 224.0 + offset[1]]))
        })
        .collect()
}

fn numbers(v: &Value) -> Option<[f32; 4]> {
    Some([v[0].as_f64()? as f32, v[1].as_f64()? as f32, v[2].as_f64()? as f32, v[3].as_f64()? as f32])
}

#[cfg(test)]
mod presentation_tests {
    use super::*;

    #[test]
    fn gpu_menu_blending_preserves_background() -> Result<()> {
        if std::env::var_os("OPENKUMITE_GPU_TEST").is_none() {
            return Ok(());
        }
        let mut renderer = kumite_render::Renderer::headless(64, 64)?;
        let mut layer = crate::debug::EguiLayer::new(renderer.device(), renderer.overlay_format(), None);
        let mut textures = Vec::new();
        let mut frame = layer.run(None, [64, 64], |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::background());
            painter.rect_filled(ctx.content_rect(), 0.0, Color32::from_rgb(100, 120, 140));
            let white = ctx.load_texture("white", egui::ColorImage::filled([1, 1], Color32::WHITE), Default::default());
            let additive = ctx.load_texture("additive", egui::ColorImage::filled([1, 1], Color32::from_rgba_premultiplied(20, 0, 0, 0)), Default::default());
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(white.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(32.0, 32.0)), uv, Color32::from_black_alpha(128));
            painter.image(additive.id(), Rect::from_min_max(pos2(32.0, 0.0), pos2(64.0, 32.0)), uv, Color32::WHITE);
            textures.extend([white, additive]);
        });
        let camera = kumite_render::Camera::new(glam::Vec3::ZERO, glam::Vec3::Z, 1.0);
        renderer.render_simple(&camera, &[], &[], &[], None, &[], Some(&mut frame))?;
        let image = renderer.capture()?;
        let evidence = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/vf4-run/blend-regression.png");
        std::fs::create_dir_all(evidence.parent().unwrap())?;
        crate::write_png(&evidence, &image)?;
        let pixel = |x: usize, y: usize| &image.rgba[(y * 64 + x) * 4..(y * 64 + x) * 4 + 3];
        assert_eq!(pixel(16, 48), &[100, 120, 140]);
        assert!(pixel(16, 16)[0].abs_diff(50) <= 1, "black tint: {:?}", pixel(16, 16));
        assert_eq!(pixel(48, 16), &[120, 120, 140], "additive preserves the destination");
        drop(frame);
        if let Some(root) = std::env::var_os("OPENKUMITE_VF4_TEST_ASSETS") {
            let mut front = Front::load(Path::new(&root))?;
            front.sync_main();
            let mut frame = layer.run(None, [64, 64], |ctx| {
                ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.content_rect(), 0.0, Color32::from_gray(128));
                front.main_rings(ctx);
            });
            renderer.render_simple(&camera, &[], &[], &[], None, &[], Some(&mut frame))?;
            let rings = renderer.capture()?;
            crate::write_png(&evidence.with_file_name("menu-rings-regression.png"), &rings)?;
            assert!(rings.rgba.as_chunks::<4>().0.iter().all(|p| p[0] >= 127 && p[1] >= 127 && p[2] >= 127), "masked rings must preserve the background");
            drop(frame);
            front.main.as_mut().unwrap().cursor.frame = 10;
            front.main.as_mut().unwrap().pika_origin = [256.0, 224.0];
            let mut frame = layer.run(None, [64, 64], |ctx| {
                ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.content_rect(), 0.0, Color32::from_gray(128));
                front.main_pika(ctx);
            });
            renderer.render_simple(&camera, &[], &[], &[], None, &[], Some(&mut frame))?;
            let spark = renderer.capture()?;
            crate::write_png(&evidence.with_file_name("menu-spark-regression.png"), &spark)?;
            assert!(spark.rgba.as_chunks::<4>().0.iter().all(|p| p[0] >= 127 && p[1] >= 127 && p[2] >= 127), "additive spark must never draw a black rectangle");
            drop(frame);
            let mut renderer = kumite_render::Renderer::headless(512, 384)?;
            let mut layer = crate::debug::EguiLayer::new(renderer.device(), renderer.overlay_format(), None);
            front.main.as_mut().unwrap().cursor.frame = 70;
            for stage in 0..5 {
                let mut frame = layer.run(None, [512, 384], |ctx| {
                    front.image(ctx, "ui/wallpaper/wp_001.png", [0.0, 0.0, 512.0, 448.0], [0.0, 0.0, 512.0, 448.0], 255);
                    if stage >= 1 {
                        front.main_backdrop(ctx);
                        front.main_rings(ctx);
                    }
                    if stage >= 2 {
                        front.main_title(ctx);
                    }
                    if stage >= 3 {
                        front.main_cursor_effects(ctx, 0.0);
                    }
                    if stage >= 4 {
                        front.draw(ctx);
                    }
                });
                renderer.render_simple(&camera, &[], &[], &[], None, &[], Some(&mut frame))?;
                crate::write_png(&evidence.with_file_name(format!("menu-layers-{stage}.png")), &renderer.capture()?)?;
            }
        }
        Ok(())
    }
}
