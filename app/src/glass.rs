//! GL side of the Liquid Glass renderer: one fullscreen-triangle program plus
//! the album-art texture (mipmapped: the mip chain is the glass frost).

use eframe::egui::{self, Pos2};
use eframe::glow::{self, HasContext};

const VERT: &str = r#"#version 330 core
void main() {
    vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;
const FRAG: &str = include_str!("glass.frag");

/// One frame's inputs, in points (absolute window coordinates).
#[derive(Clone)]
pub struct Frame {
    pub boxes: Vec<[f32; 4]>, // centre.x, centre.y, half.w, half.h
    pub rads: Vec<f32>,
    pub art: [f32; 4], // x, y, w, h
    pub art_r: f32,
    pub accent: [f32; 3],
    pub base: [f32; 3],
    pub mouse: Option<Pos2>,
    pub time: f32,
    /// draw only the glass boxes (popup layers above the page)
    pub glass_only: bool,
    /// pinned theme colour: the background follows it, not the cover
    pub fixed_tint: bool,
    pub art_alpha: f32,
    pub glass_alpha: f32,
}

pub struct Upload {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub struct Gl {
    prog: glow::Program,
    vao: glow::VertexArray,
    tex: Option<glow::Texture>,
}

impl Gl {
    pub fn new(gl: &glow::Context) -> Result<Gl, String> {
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
            Ok(Gl { prog, vao: gl.create_vertex_array()?, tex: None })
        }
    }

    fn upload(&mut self, gl: &glow::Context, up: Upload) {
        unsafe {
            let tex = match self.tex {
                Some(t) => t,
                None => match gl.create_texture() {
                    Ok(t) => t,
                    Err(_) => return,
                },
            };
            self.tex = Some(tex);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                up.w as i32,
                up.h as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&up.rgba)),
            );
            gl.generate_mipmap(glow::TEXTURE_2D);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        }
    }

    pub fn paint(&mut self, gl: &glow::Context, info: &egui::PaintCallbackInfo, f: &Frame, up: Option<Upload>) {
        if let Some(u) = up {
            self.upload(gl, u);
        }
        let vp = info.viewport_in_pixels();
        let k = info.pixels_per_point;
        let o = info.viewport.min;
        let loc = |name: &str| unsafe { gl.get_uniform_location(self.prog, name) };
        unsafe {
            gl.use_program(Some(self.prog));
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, self.tex);
            gl.uniform_1_i32(loc("u_cover").as_ref(), 0);
            gl.uniform_1_i32(loc("u_has_cover").as_ref(), self.tex.is_some() as i32);
            gl.uniform_2_f32(loc("u_res").as_ref(), vp.width_px as f32, vp.height_px as f32);
            gl.uniform_2_f32(loc("u_org").as_ref(), vp.left_px as f32, vp.from_bottom_px as f32);
            gl.uniform_1_f32(loc("u_scale").as_ref(), k);
            gl.uniform_1_f32(loc("u_time").as_ref(), f.time);
            gl.uniform_1_i32(loc("u_mode").as_ref(), f.glass_only as i32);
            gl.uniform_1_i32(loc("u_fixed").as_ref(), f.fixed_tint as i32);
            gl.uniform_1_f32(loc("u_art_alpha").as_ref(), f.art_alpha);
            gl.uniform_1_f32(loc("u_glass_alpha").as_ref(), f.glass_alpha);
            gl.uniform_4_f32(loc("u_art").as_ref(), (f.art[0] - o.x) * k, (f.art[1] - o.y) * k, f.art[2] * k, f.art[3] * k);
            gl.uniform_1_f32(loc("u_art_r").as_ref(), f.art_r * k);
            gl.uniform_3_f32(loc("u_accent").as_ref(), f.accent[0], f.accent[1], f.accent[2]);
            gl.uniform_3_f32(loc("u_base").as_ref(), f.base[0], f.base[1], f.base[2]);
            let n = f.boxes.len().min(8);
            let mut flat = [0f32; 32];
            let mut rads = [0f32; 8];
            for i in 0..n {
                let b = f.boxes[i];
                flat[i * 4] = (b[0] - o.x) * k;
                flat[i * 4 + 1] = (b[1] - o.y) * k;
                flat[i * 4 + 2] = b[2] * k;
                flat[i * 4 + 3] = b[3] * k;
                rads[i] = f.rads[i] * k;
            }
            gl.uniform_1_i32(loc("u_n").as_ref(), n as i32);
            gl.uniform_4_f32_slice(loc("u_box").as_ref(), &flat);
            gl.uniform_1_f32_slice(loc("u_rad").as_ref(), &rads);
            let m = f.mouse.map_or([-1e5, -1e5], |m| [(m.x - o.x) * k, (m.y - o.y) * k]);
            gl.uniform_2_f32(loc("u_mouse").as_ref(), m[0], m[1]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }
}
