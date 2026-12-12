// The one shader every item uses.
//
// Everything in a draw list is a rectangle in screen space, so the vertex
// stage makes a quad and the fragment stage decides what to put in it from
// a per-item uniform. One pipeline, one bind group, one shader: the draw
// list is the only thing that varies.

struct Item {
    /// The destination rectangle, in screen pixels: x, y, width, height.
    rect: vec4<f32>,
    /// The item's colour. For the fog, its alpha is the fog's opacity.
    colour: vec4<f32>,
    /// x: what kind of item this is. y: the grid's cell size in screen
    /// pixels. zw: where the grid starts, in screen pixels. (The label
    /// atlas's rectangle has its own field, so the grid keeps yzw.)
    params: vec4<f32>,
    /// The viewport's width and height, and their reciprocals.
    viewport: vec4<f32>,
    /// For a label: xy is the top-left of its rectangle in the atlas and
    /// zw its size, both in texture coordinates. Unused by other kinds.
    atlas: vec4<f32>,
    /// For a token: x is its rotation in degrees, clockwise on screen,
    /// about the rectangle's centre; y is 1 for an image cut to a circle
    /// (a token's picture) and 0 otherwise. Zero for every other kind.
    transform: vec4<f32>,
};

@group(0) @binding(0) var<uniform> item: Item;
@group(0) @binding(1) var fog_sampler: sampler;
@group(0) @binding(2) var texture: texture_2d<f32>;

const KIND_IMAGE: f32 = 0.0;
const KIND_FOG: f32 = 1.0;
const KIND_RECT: f32 = 2.0;
const KIND_GRID: f32 = 3.0;
const KIND_MARKER: f32 = 4.0;
const KIND_TEXT: f32 = 5.0;
const KIND_RING: f32 = 6.0;
const KIND_PING: f32 = 7.0;
const KIND_CIRCLE: f32 = 8.0;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    // Two triangles.
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let corner = corners[index];

    // The quad turns about its centre when the item carries a rotation.
    // The corner's uv is unchanged, so the texture turns with the quad:
    // a rotated token image is the same image, turned.
    let centre = item.rect.xy + item.rect.zw * vec2<f32>(0.5, 0.5);
    let local = (corner - vec2<f32>(0.5, 0.5)) * item.rect.zw;
    let angle = radians(item.transform.x);
    let turned = vec2<f32>(
        local.x * cos(angle) - local.y * sin(angle),
        local.x * sin(angle) + local.y * cos(angle),
    );
    let position = centre + turned;

    // Screen pixels to clip space. The y axis points down in screen space
    // and up in clip space.
    let clip = vec2<f32>(
        position.x * item.viewport.z * 2.0 - 1.0,
        1.0 - position.y * item.viewport.w * 2.0,
    );

    var out: VertexOutput;
    out.position = vec4<f32>(clip, 0.0, 1.0);
    out.uv = corner;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let kind = item.params.x;

    if (kind == KIND_FOG) {
        // The texture holds the fog's **coverage**: 0 where the cell is
        // revealed, 1 where it is shrouded. It is pre-smoothed, so a
        // bilinear sample of it is a smooth edge rather than a staircase.
        let coverage = textureSample(texture, fog_sampler, in.uv).r;
        return vec4<f32>(item.colour.rgb, coverage * item.colour.a);
    }

    if (kind == KIND_IMAGE) {
        let texel = textureSample(texture, fog_sampler, in.uv);
        var alpha = texel.a;
        // `transform.y` is the image's outline: 1 when it is a token whose
        // picture is the disc its ring and marker already draw. The cut is
        // measured in the quad's own coordinates, so it turns with the token
        // and is the same circle at every zoom. `fwidth` keeps the rim one
        // pixel soft, so a large token does not show a staircase.
        if (item.transform.y > 0.5) {
            let distance = length(in.uv - vec2<f32>(0.5, 0.5));
            let edge = max(fwidth(distance), 0.0005);
            alpha = alpha * (1.0 - smoothstep(0.5 - edge, 0.5, distance));
        }
        return vec4<f32>(texel.rgb * item.colour.rgb, alpha * item.colour.a);
    }

    if (kind == KIND_GRID) {
        // A repeating grid: a line at every cell boundary, one pixel wide.
        // The quad turns with the map, so the pattern is measured in the
        // map's own (unrotated) coordinates rather than in screen ones.
        let cell = max(item.params.y, 1.0);
        let centre = item.rect.xy + item.rect.zw * vec2<f32>(0.5, 0.5);
        let offset = in.position.xy - centre;
        let angle = radians(item.transform.x);
        let local = vec2<f32>(
            cos(angle) * offset.x + sin(angle) * offset.y,
            -sin(angle) * offset.x + cos(angle) * offset.y,
        );
        // `params.zw` is the grid's origin relative to the map's top-left.
        let unrotated = local + item.rect.zw * vec2<f32>(0.5, 0.5) - item.params.zw;
        let grid_cell = unrotated / cell;
        let fraction = fract(grid_cell);
        // The distance to the nearest cell boundary, in pixels, on each
        // axis; the line is where either axis is close to a boundary.
        let distance = min(fraction, 1.0 - fraction) * cell;
        let line = 1.0 - smoothstep(0.0, 1.0, min(distance.x, distance.y));
        return vec4<f32>(item.colour.rgb, item.colour.a * line);
    }

    if (kind == KIND_TEXT) {
        // The atlas holds coverage, one byte per texel: 0 where the glyph
        // is absent, 1 where it covers the pixel. The label's own rectangle
        // of the atlas is sampled, so one texture serves every label.
        let uv = item.atlas.xy + in.uv * item.atlas.zw;
        let coverage = textureSample(texture, fog_sampler, uv).r;
        return vec4<f32>(item.colour.rgb, coverage * item.colour.a);
    }

    if (kind == KIND_MARKER) {
        // A token with no image: a filled disc with a darker ring just
        // inside its rim, so it reads as a marker rather than a blob of
        // colour. The ring has to be a different colour from the disc: a
        // ring in the disc's own colour is invisible, which is what the
        // first render of a marker showed.
        let centre = vec2<f32>(0.5, 0.5);
        let radius = f32(0.5) - f32(0.06);
        let distance = length(in.uv - centre);
        let disc = 1.0 - smoothstep(radius - 0.02, radius, distance);
        let ring = smoothstep(radius - 0.13, radius - 0.09, distance)
            * (1.0 - smoothstep(radius - 0.05, radius - 0.02, distance));
        let ink = mix(item.colour.rgb, item.colour.rgb * f32(0.25), ring);
        return vec4<f32>(ink, item.colour.a * disc);
    }

    if (kind == KIND_RING) {
        // The DM's selection ring: a band at the token's rim. A circle,
        // like the original's ring, so it needs no rotation of its own.
        let distance = length(in.uv - vec2<f32>(0.5, 0.5));
        let inner = f32(0.45);
        let outer = f32(0.5);
        let band = smoothstep(inner - 0.015, inner, distance)
            * (1.0 - smoothstep(outer - 0.015, outer, distance));
        return vec4<f32>(item.colour.rgb, item.colour.a * band);
    }

    if (kind == KIND_PING) {
        // A ping: a thin ring around the point. The caller grows the
        // rectangle and fades the colour; this only cuts the hole, as the
        // original's `ringBufferGeometry` does.
        let distance = length(in.uv - vec2<f32>(0.5, 0.5));
        let inner = f32(0.46);
        let outer = f32(0.5);
        let band = smoothstep(inner - 0.03, inner, distance)
            * (1.0 - smoothstep(outer - 0.01, outer, distance));
        return vec4<f32>(item.colour.rgb, item.colour.a * band);
    }

    if (kind == KIND_CIRCLE) {
        // A stroked circle whose thickness is `params.y`, as a fraction of
        // the radius. A dot asks for 1.0, which leaves no hole.
        let distance = length(in.uv - vec2<f32>(0.5, 0.5));
        let band_ratio = clamp(item.params.y, 0.0, 1.0);
        let inner = f32(0.5) - band_ratio * f32(0.5);
        let outer = f32(0.5);
        let band = smoothstep(inner - 0.01, inner + 0.01, distance)
            * (1.0 - smoothstep(outer - 0.01, outer, distance));
        return vec4<f32>(item.colour.rgb, item.colour.a * band);
    }

    // A solid rectangle: the ambient lights.
    return item.colour;
}

fn unused_probe() -> f32 {
    return 0.0;
}
