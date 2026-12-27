#![cfg(target_os = "linux")]

use gpui::{
    BorderStyle, Bounds, ContentMask, Corners, DevicePixels, Edges, Hsla, PlatformHeadlessRenderer, Point, Quad, Scene, Size,
};
use gpui_wgpu::WgpuHeadlessRenderer;
use std::sync::Arc;

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const BLACK: [u8; 4] = [0, 0, 0, 255];

fn device_size(width: i32, height: i32) -> Size<DevicePixels> {
    Size {
        width: DevicePixels(width),
        height: DevicePixels(height),
    }
}

fn solid_quad(x: f32, y: f32, width: f32, height: f32, color: Hsla) -> Quad {
    let bounds = Bounds {
        origin: Point {
            x: x.into(),
            y: y.into(),
        },
        size: Size {
            width: width.into(),
            height: height.into(),
        },
    };
    Quad {
        order: 0,
        border_style: BorderStyle::Solid,
        bounds,
        content_mask: ContentMask { bounds },
        background: color.into(),
        border_color: color,
        corner_radii: Corners::default(),
        border_widths: Edges::default(),
    }
}

/// Channels are compared with a small tolerance so the assertions hold across
/// drivers without pinning exact rasterizer output.
fn assert_pixel(image: &image::RgbaImage, x: u32, y: u32, expected: [u8; 4]) {
    let actual = image.get_pixel(x, y).0;
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(actual, expected)| actual.abs_diff(expected) <= 3),
        "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
    );
}

#[derive(Debug)]
struct TestPicture {
    state: std::sync::Mutex<TestPixels>,
}

#[derive(Debug)]
struct TestPixels {
    size: Size<DevicePixels>,
    color: [u8; 4],
    damage: Bounds<DevicePixels>,
    asked: Vec<Option<Size<DevicePixels>>>,
}

impl gpui::LivePicture for TestPicture {
    fn id(&self) -> u64 {
        7
    }

    fn upload(
        &self,
        kept: Option<Size<DevicePixels>>,
        write: &mut dyn FnMut(gpui::LivePixels<'_>),
    ) {
        let mut state = self.state.lock().unwrap();
        state.asked.push(kept);
        let stride = state.size.width.0 as u32 * 4 + 8;
        let mut bytes = vec![0; stride as usize * state.size.height.0 as usize];
        for row in bytes.chunks_mut(stride as usize) {
            for pixel in row[..stride as usize - 8].chunks_mut(4) {
                pixel.copy_from_slice(&state.color);
            }
        }
        write(gpui::LivePixels {
            size: state.size,
            bytes_per_row: stride,
            damage: state.damage,
            bytes: &bytes,
        });
    }
}

fn device_bounds(x: i32, y: i32, width: i32, height: i32) -> Bounds<DevicePixels> {
    Bounds {
        origin: Point {
            x: DevicePixels(x),
            y: DevicePixels(y),
        },
        size: device_size(width, height),
    }
}

#[test]
fn live_pictures_update_in_place_under_clips_overlays_and_opacity() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let picture = Arc::new(TestPicture {
        state: std::sync::Mutex::new(TestPixels {
            size: device_size(32, 32),
            color: [0, 0, 255, 0],
            damage: device_bounds(0, 0, 32, 32),
            asked: Vec::new(),
        }),
    });
    let scene = |opacity: f32| {
        let mut scene = Scene::default();
        let Quad { bounds, .. } = solid_quad(16.0, 0.0, 40.0, 32.0, gpui::red());
        let Quad { bounds: clip, .. } = solid_quad(0.0, 0.0, 64.0, 24.0, gpui::red());
        scene.insert_primitive(gpui::PaintSurface {
            order: 0,
            bounds,
            content_mask: ContentMask { bounds: clip },
            picture: picture.clone(),
            opacity,
        });
        scene.insert_primitive(solid_quad(40.0, 0.0, 24.0, 8.0, gpui::blue()));
        scene.finish();
        scene
    };
    let drawn = renderer.render_scene_to_image(&scene(1.0), device_size(64, 32))?;
    assert_pixel(&drawn, 8, 16, BLACK);
    assert_pixel(&drawn, 16, 16, RED);
    assert_pixel(&drawn, 47, 16, RED);
    assert_pixel(&drawn, 48, 16, BLACK);
    assert_pixel(&drawn, 44, 4, BLUE);
    assert_pixel(&drawn, 20, 28, BLACK);

    {
        let mut state = picture.state.lock().unwrap();
        state.color = [255, 0, 0, 0];
        state.damage = device_bounds(4, 12, 4, 4);
    }
    let drawn = renderer.render_scene_to_image(&scene(1.0), device_size(64, 32))?;
    assert_pixel(&drawn, 19, 13, RED);
    assert_pixel(&drawn, 20, 13, BLUE);
    assert_pixel(&drawn, 23, 15, BLUE);
    assert_pixel(&drawn, 24, 15, RED);

    picture.state.lock().unwrap().size = device_size(20, 20);
    let drawn = renderer.render_scene_to_image(&scene(0.5), device_size(64, 32))?;
    assert_pixel(&drawn, 30, 16, [0, 0, 128, drawn.get_pixel(30, 16).0[3]]);
    assert_pixel(&drawn, 40, 16, BLACK);

    let mut empty = Scene::default();
    empty.insert_primitive(solid_quad(0.0, 0.0, 8.0, 8.0, gpui::red()));
    empty.finish();
    renderer.render_scene_to_image(&empty, device_size(64, 32))?;
    renderer.render_scene_to_image(&scene(1.0), device_size(64, 32))?;
    let kept = Some(device_size(32, 32));
    assert_eq!(picture.state.lock().unwrap().asked, [None, kept, kept, None]);
    Ok(())
}
