//! Liquid Glass prototype: one fragment shader draws a moving "content layer"
//! and every glass shape with edge lensing, blur, dispersion, saturation,
//! luminance-mapped tint, specular rim, touch glow and smooth-min merging.
//! Drag the shapes with the mouse; push the small buttons together to see
//! them merge like droplets.

#![windows_subsystem = "windows"]

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Vec2};
use eframe::{egui_glow, glow};
use glow::HasContext;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const VERT: &str = r#"#version 330 core
void main() {
    vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;
const FRAG: &str = include_str!("glass.frag");

#[derive(Clone, Copy)]
struct Params {
    refr: f32,
    blur: f32,
    bezel: f32,
    chroma: f32,
    tint: f32,
    sat: f32,
    merge: f32,
    light_deg: f32,
    tint_col: [f32; 3],
}

impl Default for Params {
    fn default() -> Self {
        Params { refr: 26.0, blur: 14.0, bezel: 22.0, chroma: 3.0, tint: 0.35, sat: 1.35, merge: 26.0, light_deg: 125.0, tint_col: [0.76, 0.21, 0.56] }
    }
}

struct Shape {
    c: Pos2,
    h: Vec2,
    r: f32,
    label: &'static str,
}

/// Everything the paint callback needs for one frame (shape geometry in points).
#[derive(Clone)]
struct Frame {
    t: f32,
    boxes: Vec<[f32; 4]>,
    rads: Vec<f32>,
    mouse: Option<Pos2>,
    p: Params,
}

struct GlassGl {
    prog: glow::Program,
    vao: glow::VertexArray,
}

impl GlassGl {
    fn new(gl: &glow::Context) -> Result<GlassGl, String> {
        unsafe {
            let prog = gl.create_program()?;
            let mut shaders = Vec::new();
            for (kind, src) in [(glow::VERTEX_SHADER, VERT), (glow::FRAGMENT_SHADER, FRAG)] {
                let s = gl.create_shader(kind)?;
                gl.shader_source(s, src);
                gl.compile_shader(s);
                if !gl.get_shader_compile_status(s) {
                    return Err(gl.get_shader_info_log(s));
                }
                gl.attach_shader(prog, s);
                shaders.push(s);
            }
            gl.link_program(prog);
            if !gl.get_program_link_status(prog) {
                return Err(gl.get_program_info_log(prog));
            }
            for s in shaders {
                gl.detach_shader(prog, s);
                gl.delete_shader(s);
            }
            let vao = gl.create_vertex_array()?;
            Ok(GlassGl { prog, vao })
        }
    }

    fn paint(&self, gl: &glow::Context, info: &egui::PaintCallbackInfo, f: &Frame) {
        let vp = info.viewport_in_pixels();
        let k = info.pixels_per_point;
        let origin = info.viewport.min;
        let u = |name: &str| unsafe { gl.get_uniform_location(self.prog, name) };
        unsafe {
            gl.use_program(Some(self.prog));
            gl.bind_vertex_array(Some(self.vao));
            gl.uniform_2_f32(u("u_res").as_ref(), vp.width_px as f32, vp.height_px as f32);
            gl.uniform_2_f32(u("u_org").as_ref(), vp.left_px as f32, vp.from_bottom_px as f32);
            gl.uniform_1_f32(u("u_time").as_ref(), f.t);
            gl.uniform_1_i32(u("u_n").as_ref(), f.boxes.len().min(8) as i32);
            let mut flat = [0f32; 32];
            let mut rads = [0f32; 8];
            for (i, b) in f.boxes.iter().take(8).enumerate() {
                flat[i * 4] = (b[0] - origin.x) * k;
                flat[i * 4 + 1] = (b[1] - origin.y) * k;
                flat[i * 4 + 2] = b[2] * k;
                flat[i * 4 + 3] = b[3] * k;
                rads[i] = f.rads[i] * k;
            }
            gl.uniform_4_f32_slice(u("u_box").as_ref(), &flat);
            gl.uniform_1_f32_slice(u("u_rad").as_ref(), &rads);
            let m = f.mouse.map_or([-1e5, -1e5], |m| [(m.x - origin.x) * k, (m.y - origin.y) * k]);
            gl.uniform_2_f32(u("u_mouse").as_ref(), m[0], m[1]);
            gl.uniform_1_f32(u("u_scale").as_ref(), k);
            gl.uniform_1_f32(u("u_merge").as_ref(), f.p.merge * k);
            gl.uniform_1_f32(u("u_refr").as_ref(), f.p.refr);
            gl.uniform_1_f32(u("u_blur").as_ref(), f.p.blur);
            gl.uniform_1_f32(u("u_bezel").as_ref(), f.p.bezel);
            gl.uniform_1_f32(u("u_chroma").as_ref(), f.p.chroma);
            gl.uniform_1_f32(u("u_tint").as_ref(), f.p.tint);
            gl.uniform_1_f32(u("u_sat").as_ref(), f.p.sat);
            gl.uniform_1_f32(u("u_light_ang").as_ref(), f.p.light_deg.to_radians());
            let c = f.p.tint_col;
            gl.uniform_3_f32(u("u_tint_col").as_ref(), c[0], c[1], c[2]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
    }
}

struct App {
    gl: Arc<Mutex<GlassGl>>,
    shapes: Vec<Shape>,
    drag: Option<usize>,
    p: Params,
    t0: Instant,
    animate: bool,
    show_panel: bool,
    fps: (Instant, u32, f32),
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> App {
        let gl = cc.gl.as_ref().expect("glow backend");
        let glass = GlassGl::new(gl).unwrap_or_else(|e| panic!("shader: {e}"));
        // positions are relative to the window's top-left, in points
        let shapes = vec![
            Shape { c: Pos2::new(860.0, 330.0), h: Vec2::new(250.0, 165.0), r: 38.0, label: "card" },
            Shape { c: Pos2::new(720.0, 720.0), h: Vec2::new(340.0, 40.0), r: 40.0, label: "bar" },
            Shape { c: Pos2::new(1170.0, 120.0), h: Vec2::new(30.0, 30.0), r: 30.0, label: "prev" },
            Shape { c: Pos2::new(1250.0, 120.0), h: Vec2::new(30.0, 30.0), r: 30.0, label: "play" },
            Shape { c: Pos2::new(1330.0, 120.0), h: Vec2::new(30.0, 30.0), r: 30.0, label: "next" },
        ];
        App { gl: Arc::new(Mutex::new(glass)), shapes, drag: None, p: Params::default(), t0: Instant::now(), animate: true, show_panel: true, fps: (Instant::now(), 0, 0.0) }
    }

    fn hit(&self, p: Pos2) -> Option<usize> {
        // topmost = last; rounded-box distance test in points
        (0..self.shapes.len()).rev().find(|&i| {
            let s = &self.shapes[i];
            let q = (p - s.c).abs() - s.h + Vec2::splat(s.r);
            let d = q.max(Vec2::ZERO).length() + q.x.max(q.y).min(0.0) - s.r;
            d <= 0.0
        })
    }
}

fn icon(p: &egui::Painter, c: Pos2, kind: &str, col: Color32) {
    use egui::{Shape as S, Stroke};
    match kind {
        "play" => {
            p.add(S::convex_polygon(vec![c + Vec2::new(-6.0, -10.0), c + Vec2::new(11.0, 0.0), c + Vec2::new(-6.0, 10.0)], col, Stroke::NONE));
        }
        "prev" | "next" => {
            let s = if kind == "next" { 1.0 } else { -1.0 };
            for dx in [-6.0, 4.0] {
                let b = c + Vec2::new(dx * s, 0.0);
                p.add(S::convex_polygon(vec![b + Vec2::new(-5.0 * s, -8.0), b + Vec2::new(6.0 * s, 0.0), b + Vec2::new(-5.0 * s, 8.0)], col, Stroke::NONE));
            }
        }
        _ => {}
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        // fps counter
        self.fps.1 += 1;
        let el = self.fps.0.elapsed().as_secs_f32();
        if el >= 0.5 {
            self.fps.2 = self.fps.1 as f32 / el;
            self.fps = (Instant::now(), 0, self.fps.2);
        }

        {
            let rect = ui.max_rect();
            let resp = ui.interact(rect, ui.scope_id().with("stage"), Sense::click_and_drag());
            let pointer = ctx.input(|i| i.pointer.hover_pos());
            if resp.drag_started() {
                self.drag = pointer.and_then(|p| self.hit(p - rect.min.to_vec2()));
            }
            if resp.dragged() {
                if let Some(i) = self.drag {
                    let d = resp.drag_delta();
                    self.shapes[i].c += d;
                }
            }
            if resp.drag_stopped() {
                self.drag = None;
            }

            let t = if self.animate { self.t0.elapsed().as_secs_f32() } else { 0.0 };
            let f = Frame {
                t,
                boxes: self.shapes.iter().map(|s| [s.c.x + rect.min.x, s.c.y + rect.min.y, s.h.x, s.h.y]).collect(),
                rads: self.shapes.iter().map(|s| s.r).collect(),
                mouse: pointer,
                p: self.p,
            };
            let gl = self.gl.clone();
            let cb = egui_glow::CallbackFn::new(move |info, painter| {
                gl.lock().unwrap().paint(painter.gl(), &info, &f);
            });
            ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(cb) });

            // content on top of the glass (white, the way Apple puts symbols on glass)
            let pt = ui.painter();
            let o = rect.min.to_vec2();
            for s in &self.shapes {
                let c = s.c + o;
                match s.label {
                    "card" => {
                        pt.text(c + Vec2::new(-s.h.x + 34.0, -s.h.y + 46.0), Align2::LEFT_TOP, "Şu an çalıyor", FontId::proportional(15.0), Color32::from_white_alpha(200));
                        pt.text(c + Vec2::new(-s.h.x + 34.0, -s.h.y + 72.0), Align2::LEFT_TOP, "Ultra Slowed", FontId::proportional(34.0), Color32::WHITE);
                        pt.text(c + Vec2::new(-s.h.x + 34.0, -s.h.y + 116.0), Align2::LEFT_TOP, "HARDX, ELECTROSOULS", FontId::proportional(18.0), Color32::from_white_alpha(210));
                        let bar = Rect::from_min_size(c + Vec2::new(-s.h.x + 34.0, s.h.y - 64.0), Vec2::new(s.h.x * 2.0 - 68.0, 5.0));
                        pt.rect_filled(bar, 3.0, Color32::from_white_alpha(60));
                        pt.rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * 0.41, 5.0)), 3.0, Color32::WHITE);
                        pt.text(bar.left_bottom() + Vec2::new(0.0, 12.0), Align2::LEFT_TOP, "1:42", FontId::proportional(13.0), Color32::from_white_alpha(200));
                        pt.text(bar.right_bottom() + Vec2::new(0.0, 12.0), Align2::RIGHT_TOP, "-2:26", FontId::proportional(13.0), Color32::from_white_alpha(200));
                    }
                    "bar" => {
                        pt.text(c + Vec2::new(-s.h.x + 30.0, 0.0), Align2::LEFT_CENTER, "Ultra Slowed  ·  HARDX", FontId::proportional(16.0), Color32::WHITE);
                        icon(pt, c + Vec2::new(60.0, 0.0), "prev", Color32::WHITE);
                        icon(pt, c + Vec2::new(110.0, 0.0), "play", Color32::WHITE);
                        icon(pt, c + Vec2::new(160.0, 0.0), "next", Color32::WHITE);
                    }
                    k => icon(pt, c, k, Color32::WHITE),
                }
            }
            pt.text(rect.left_bottom() + Vec2::new(14.0, -12.0), Align2::LEFT_BOTTOM, format!("{:.0} fps  ·  sürükle: şekilleri taşı  ·  küçük düğmeleri birbirine yaklaştır  ·  F1: ayarlar", self.fps.2), FontId::proportional(13.0), Color32::from_white_alpha(170));
        }

        if ctx.input(|i| i.key_pressed(egui::Key::F1)) {
            self.show_panel = !self.show_panel;
        }
        let mut open = self.show_panel;
        egui::Window::new("Cam ayarları").open(&mut open).default_pos([20.0, 20.0]).resizable(false).show(ctx, |ui| {
            let p = &mut self.p;
            ui.add(egui::Slider::new(&mut p.refr, 0.0..=80.0).text("kırılma"));
            ui.add(egui::Slider::new(&mut p.bezel, 4.0..=80.0).text("kenar eğimi"));
            ui.add(egui::Slider::new(&mut p.blur, 0.0..=40.0).text("bulanıklık"));
            ui.add(egui::Slider::new(&mut p.chroma, 0.0..=12.0).text("renk ayrışması"));
            ui.add(egui::Slider::new(&mut p.sat, 0.5..=2.0).text("doygunluk"));
            ui.add(egui::Slider::new(&mut p.tint, 0.0..=1.0).text("renk tonu"));
            ui.add(egui::Slider::new(&mut p.merge, 1.0..=80.0).text("birleşme"));
            ui.add(egui::Slider::new(&mut p.light_deg, 0.0..=360.0).text("ışık açısı"));
            ui.horizontal(|ui| {
                ui.label("ton rengi");
                ui.color_edit_button_rgb(&mut p.tint_col);
            });
            ui.checkbox(&mut self.animate, "arka plan hareketli");
            if ui.button("Varsayılan").clicked() {
                *p = Params::default();
            }
        });
        self.show_panel = open;

        // redraw only while something moves
        // (the NVIDIA driver can override vsync, so cap it ourselves: ~120 fps)
        if self.animate || self.drag.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(8));
        }
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Liquid Glass denemesi").with_inner_size([1440.0, 800.0]),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native("Liquid Glass denemesi", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
