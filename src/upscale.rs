//! Vergroot het beeld van oude consoles op de videochip.
//!
//! Aan: lange schuine lijnen worden glad getrokken, in plaats van trapjes van grote blokken.
//! Al het andere blijft precies zoals het getekend is; filters die elke hoek afronden maken van
//! kleine letters en gezichten vlekken. Uit: de beeldpunten blijven blokjes, maar wel allemaal even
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

// Hoe ver de rand schuin doorloopt, tot vijf beeldpunten: aan beide kanten dezelfde kleur.
int run(vec3 e, vec3 f, ivec2 way) {
    for (int n = 1; n <= 5; n++) {
        if (!same(e, near(way.x * n, way.y * n)) || !same(f, near(1 + way.x * n, way.y * n))) return n - 1;
    }
    return 5;
}

// Loopt de rand vijf treden lang in stappen van twee? `tall`: van twee hoog in plaats van breed.
bool treads(vec3 e, vec3 f, bool tall) {
    for (int n = -2; n <= 2; n++) {
        ivec2 last = ivec2(-2 * n, n), before = last - ivec2(1, 0), after = last + ivec2(1, 0);
        if (tall) { last = last.yx; before = before.yx; after = after.yx; }
        if (!same(e, near(last.x, last.y)) || !same(e, near(before.x, before.y)) || !same(f, near(after.x, after.y))) return false;
    }
    return true;
}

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
        vec3 ground = blocks(pos);
        float best = 0.0;
        vec3 cut = e;
        float soft = 0.7 / min(scale.x, scale.y);
        // Elk van de vier hoeken, steeds gedraaid alsof het de hoek rechtsonder is.
        for (int k = 0; k < 4; k++) {
            vec2 q = vec2(dot(mid, vec2(turn_x)), dot(mid, vec2(turn_y))) + 0.5;
            vec3 f = near(1, 0), h = near(0, 1);
            if (q.x + q.y > 1.0 && !same(e, f) && !same(e, h) && same(f, h)) {
                // Alleen een lange lijn is echt schuin. Korte stukjes horen bij de tekening: letters en
                // figuurtjes worden onleesbaar als je die afrondt.
                int up = run(e, f, ivec2(1, -1)), down = run(e, f, ivec2(-1, 1));
                float amount = 0.0;
                bool line = false;
                if (up + down >= 5) {
                    line = true;
                    amount = smoothstep(-soft, soft, (q.x + q.y - 1.5) * 0.7071);
                } else if (treads(e, f, false)) {
                    // Treden van twee breed, en van twee hoog.
                    line = true;
                    amount = smoothstep(-soft, soft, (0.5 * q.x + q.y - 1.25) * 0.8944);
                } else if (treads(e, f, true)) {
                    line = true;
                    amount = smoothstep(-soft, soft, (q.x + 0.5 * q.y - 1.25) * 0.8944);
                }
                if (line) {
                    // Hier bepaalt de schuine lijn de rand, niet het blokje.
                    ground = e;
                    best = amount;
                    cut = f;
                }
            }
            ivec2 old = turn_x;
            turn_x = turn_y;
            turn_y = -old;
        }
        color = vec4(mix(ground, cut, best), 1.0);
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

/// Hoeveel schermpunten elk beeldpunt groot wordt. Scheelt het weinig, dan een heel aantal:
/// daarmee zijn alle beeldpunten even groot en zonder grijze randjes.
pub fn whole_scale(fit: f32) -> f32 {
    let whole = fit.floor();
    if whole >= 1.0 && whole / fit > 0.93 { whole } else { fit }
}

#[cfg(test)]
mod tests {
    use super::whole_scale;

    #[test]
    fn scale_is_whole_when_that_costs_little() {
        assert_eq!(whole_scale(6.25), 6.0);
        assert_eq!(whole_scale(1600.0 / 144.0), 11.0);
        assert_eq!(whole_scale(7.5), 7.0);
        assert_eq!(whole_scale(5.5), 5.5);
        assert_eq!(whole_scale(0.8), 0.8);
    }
}
