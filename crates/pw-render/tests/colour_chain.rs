//! The colour chain, proved without a GPU.
//!
//! A map's pixel reaches the screen through four links, and this file pins
//! the two that live on this side of the shell:
//!
//! 1. the map is uploaded **as the file's bytes** (`gpu::TEXTURE_FORMAT`),
//!    so sampling does not decode sRGB;
//! 2. the frame is drawn into a target that **stores those values**
//!    (`gpu::READBACK_FORMAT`, `gpu::present::PRESENT_FORMAT`), so writing
//!    does not encode.
//!
//! The shell is the other half: GPUI's polychrome atlas is `Bgra8Unorm` and
//! its shader applies no transform (see `gpu::present`'s documentation and
//! the report that came with this test).
//!
//! The arithmetic below is the *model* of those formats, not a copy of the
//! renderer: `sampled` is what a sample from the texture format yields,
//! `written` is what the target stores. If someone flips one format without
//! the others, the identity test fails for every byte.

use pw_render::gpu::present::PRESENT_FORMAT;
use pw_render::gpu::{READBACK_FORMAT, TEXTURE_FORMAT};

/// The sRGB transfer function, as the hardware applies it when decoding a
/// `*UnormSrgb` sample.
fn srgb_decode(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

/// The same function the other way, as the hardware applies it when writing
/// to a `*UnormSrgb` target.
fn srgb_encode(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

/// The number the shader sees for a byte of a texture in this format.
fn sampled(byte: u8) -> f32 {
    let value = byte as f32 / 255.0;
    if TEXTURE_FORMAT.is_srgb() {
        srgb_decode(value)
    } else {
        value
    }
}

/// The byte a target in this format stores for a shader value.
fn written(value: f32, target: wgpu::TextureFormat) -> u8 {
    let value = if target.is_srgb() {
        srgb_encode(value)
    } else {
        value
    };
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

/// The frame's own compositing, in the space the bytes are stored in: the
/// straight-alpha "over" an `*Unorm` target performs.
fn over(dst: u8, src: u8, alpha: f32, target: wgpu::TextureFormat) -> u8 {
    written(sampled(dst) * (1.0 - alpha) + sampled(src) * alpha, target)
}

/// The blend an **sRGB target** would produce, for contrast: both colours are
/// decoded, mixed in linear light, then encoded again. This is the value the
/// bug produced, and naming it is what makes the difference checkable rather
/// than merely different.
fn linear_light_over(dst: u8, src: u8, alpha: f32) -> u8 {
    let mixed =
        srgb_decode(dst as f32 / 255.0) * (1.0 - alpha) + srgb_decode(src as f32 / 255.0) * alpha;
    (srgb_encode(mixed) * 255.0).round().clamp(0.0, 255.0) as u8
}

/// A map's byte leaves the renderer as itself, through either output.
#[test]
fn every_byte_of_the_map_survives_the_chain() {
    for byte in 0..=255u8 {
        for target in [PRESENT_FORMAT, READBACK_FORMAT] {
            assert_eq!(
                written(sampled(byte), target),
                byte,
                "{byte} did not survive the chain into {target:?}"
            );
        }
    }
}

/// No link stores colour in a way that transforms it: the texture is not an
/// sRGB format and neither target is.
#[test]
fn no_link_in_the_chain_is_an_srgb_format() {
    assert!(
        !TEXTURE_FORMAT.is_srgb(),
        "the map would be decoded on sample"
    );
    assert!(
        !READBACK_FORMAT.is_srgb(),
        "a dump would be encoded on write"
    );
    assert!(
        !PRESENT_FORMAT.is_srgb(),
        "GPUI would be handed encoded bytes"
    );
}

/// The DM's hidden token, at half opacity, over the mid grey of the proof
/// map: the value a person computing 50% in sRGB predicts, not the linear
/// one.
#[test]
fn a_half_opacity_token_is_the_half_a_person_computes() {
    // The token's own colour is sRGB red (255, 0, 0) and the map is
    // (128, 128, 128); half of each channel, in the file's space. A GPU's
    // float-to-unorm conversion may round a .5 either way, so the tie gets a
    // tolerance; the difference being tested against does not.
    let red = over(128, 255, 0.5, PRESENT_FORMAT);
    assert!(
        (191..=192).contains(&red),
        "half of 128 and 255 in sRGB is 191.5, got {red}"
    );
    assert!(matches!(over(128, 0, 0.5, PRESENT_FORMAT), 63 | 64));

    // Stated as a refusal, so this test fails if the chain ever moves to
    // linear-light blending: decoding both, blending, encoding gives 205.
    let linear = linear_light_over(128, 255, 0.5);
    assert_eq!(linear, 205);
    assert_ne!(red, linear);
}

/// The DM's half-opacity fog over the paper of the proof map (244, 241,
/// 232): a 50% veil in the file's space, which is what the DM sees.
#[test]
fn the_dms_half_opacity_fog_is_a_half_veil_in_the_files_space() {
    // Black at alpha 0.5 over the paper pixel: (122, 120.5, 116).
    for (dst, expected) in [(244u8, 122u8), (241, 120), (232, 116)] {
        let got = over(dst, 0, 0.5, PRESENT_FORMAT);
        assert!(
            got.abs_diff(expected) <= 1,
            "half of {dst} is {}, got {got}",
            dst / 2
        );
    }

    // The linear-light blend over the same pixel would be much lighter, and
    // is what an sRGB target produces; say its value so a regression is
    // recognisable rather than merely different.
    let linear = linear_light_over(244, 0, 0.5);
    assert_eq!(linear, 179);
}
