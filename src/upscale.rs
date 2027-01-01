//! Vergroot het beeld van oude consoles op de videochip.
//!
//! Aan: schuine randen worden herkend en glad getrokken, in plaats van trapjes van grote blokken.
//! Het idee komt van de bekende xBR-filters: kijk per beeldpunt welke kant een rand op loopt, en
//! snijd de hoek af langs die lijn. Uit: de beeldpunten blijven blokjes, maar wel allemaal even
//! groot, ook als het scherm geen heel aantal keer groter is.

use eframe::egui::{self, Rect, TextureId};
use eframe::{egui_glow, glow};
use glow::HasContext;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Shader {
    /// `Some(None)`: deze videochip kan het niet.
    program: Option<Option<(glow::Program, glow::VertexArray)>>,
}

#[derive(Default, Clone)]
pub struct Upscaler(Arc<Mutex<Shader>>);

const VERTEX: &str = "out vec2 uv; void main() { vec2 p = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1)) * 2.0; uv = vec2(p.x, 1.0 - p.y); gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0); }";

const FRAGMENT: &str = "
uniform sampler2D image;
uniform vec2 scale;
uniform bool smooth_edges;
in vec2 uv;
out vec4 color;

ivec2 size;
ivec2 base;
ivec2 turn_x;
ivec2 turn_y;

vec3 at(ivec2 p) { return texelFetch(image, clamp(p, ivec2(0), size - 1), 0).rgb; }
// Buur van het middelste beeldpunt, gezien vanuit de hoek die we bekijken.
vec3 near(int x, int y) { return at(base + turn_x * x + turn_y * y); }

// Hoe verschillend twee kleuren voor het oog zijn.
float diff(vec3 a, vec3 b) {
    vec3 d = a - b;
    float y = dot(d, vec3(0.299, 0.587, 0.114));
    return 0.75 * abs(y) + 0.3 * abs(d.b - y) + 0.35 * abs(d.r - y);
}
bool same(vec3 a, vec3 b) { return diff(a, b) < 0.06; }

// Scherpe blokjes met een rand van precies een schermpunt.
vec3 blocks(vec2 pos) {
    vec2 p = pos - 0.5;
    vec2 f = clamp((fract(p) - 0.5) * scale + 0.5, 0.0, 1.0);
    ivec2 i = ivec2(floor(p));
    return mix(mix(at(i), at(i + ivec2(1, 0)), f.x), mix(at(i + ivec2(0, 1)), at(i + ivec2(1, 1)), f.x), f.y);
}

void main() {
    size = textureSize(image, 0);
    vec2 pos = uv * vec2(size);
    if (!smooth_edges) {
        color = vec4(blocks(pos), 1.0);
    } else {
        base = ivec2(floor(pos));
        vec2 mid = fract(pos) - 0.5;
        turn_x = ivec2(1, 0);
        turn_y = ivec2(0, 1);
        vec3 e = at(base);
        float best = 0.0;
        vec3 cut = e;
        // Elk van de vier hoeken, steeds gedraaid alsof het de hoek rechtsonder is.
        for (int k = 0; k < 4; k++) {
            vec2 q = vec2(dot(mid, vec2(turn_x)), dot(mid, vec2(turn_y))) + 0.5;
            vec3 f = near(1, 0), h = near(0, 1);
            // In een vlak is er niets te snijden; dat scheelt de videochip het meeste werk.
            if (q.x + q.y > 0.9 && !same(e, f) && !same(e, h)) {
                vec3 b = near(0, -1), c = near(1, -1), d = near(-1, 0), g = near(-1, 1), i = near(1, 1);
                vec3 f4 = near(2, 0), i4 = near(2, 1), h5 = near(0, 2), i5 = near(1, 2);
                float along = diff(e, c) + diff(e, g) + diff(i, h5) + diff(i, f4) + 4.0 * diff(h, f);
                float across = diff(h, d) + diff(h, i5) + diff(f, i4) + diff(f, b) + 4.0 * diff(e, i);
                bool corner = (!same(f, b) && !same(f, c)) || (!same(h, d) && !same(h, g)) ||
                    (same(e, i) && ((!same(f, f4) && !same(f, i4)) || (!same(h, h5) && !same(h, i5)))) ||
                    same(e, g) || same(e, c);
                if (along < across && corner) {
                    float soft = 0.7 / min(scale.x, scale.y);
                    // Schuin onder 45 graden, en vlakke en steile lijnen.
                    float amount = smoothstep(-soft, soft, (q.x + q.y - 1.5) * 0.7071);
                    if (2.0 * diff(f, g) <= diff(h, c) && !same(e, g) && !same(d, g))
                        amount = max(amount, smoothstep(-soft, soft, (0.5 * q.x + q.y - 1.0) * 0.8944));
                    if (diff(f, g) >= 2.0 * diff(h, c) && !same(e, c) && !same(b, c))
                        amount = max(amount, smoothstep(-soft, soft, (q.x + 0.5 * q.y - 1.0) * 0.8944));
                    if (amount > best) {
                        best = amount;
                        cut = diff(e, f) <= diff(e, h) ? f : h;
                    }
                }
            }
            ivec2 old = turn_x;
            turn_x = turn_y;
            turn_y = -old;
        }
        color = vec4(mix(e, cut, best), 1.0);
    }
}";

impl Shader {
    fn get(&mut self, gl: &glow::Context) -> Option<(glow::Program, glow::VertexArray)> {
        *self.program.get_or_insert_with(|| match build(gl) {
            Ok(program) => Some(program),
            Err(e) => {
                eprintln!("Opschalen kan niet: {e}");
                None
            }
        })
    }
}

fn build(gl: &glow::Context) -> Result<(glow::Program, glow::VertexArray), String> {
    // SAFETY: gewone OpenGL-aanroepen op de actieve context.
    unsafe {
        let es = gl.get_parameter_string(glow::VERSION).contains("OpenGL ES");
        let head = if es { "#version 300 es\nprecision highp float;\nprecision highp int;\n" } else { "#version 330 core\n" };
        let program = gl.create_program()?;
        for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{head}{source}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader));
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program));
        }
        Ok((program, gl.create_vertex_array()?))
    }
}

impl Upscaler {
    /// Tekent `picture` (van `size` beeldpunten) over heel `area`. Kan de videochip het niet, dan gewoon.
    pub fn paint(&self, ui: &egui::Ui, picture: TextureId, size: egui::Vec2, area: Rect, smooth: bool) {
        if matches!(self.0.lock().unwrap().program, Some(None)) {
            let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(picture, area, uv, egui::Color32::WHITE);
            return;
        }
        let shader = self.0.clone();
        let callback = egui_glow::CallbackFn::new(move |info, painter| {
            let gl = painter.gl();
            let (Some((program, array)), Some(texture)) = (shader.lock().unwrap().get(gl), painter.texture(picture)) else { return };
            let view = info.viewport_in_pixels();
            // SAFETY: gewone OpenGL-aanroepen; egui zet na ons zijn eigen toestand terug.
            unsafe {
                gl.disable(glow::BLEND);
                gl.use_program(Some(program));
                gl.bind_vertex_array(Some(array));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                let place = |name| gl.get_uniform_location(program, name);
                gl.uniform_1_i32(place("image").as_ref(), 0);
                gl.uniform_1_i32(place("smooth_edges").as_ref(), smooth as i32);
                gl.uniform_2_f32(place("scale").as_ref(), view.width_px as f32 / size.x, view.height_px as f32 / size.y);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.enable(glow::BLEND);
            }
        });
        ui.painter().add(egui::PaintCallback { rect: area, callback: Arc::new(callback) });
    }
}
