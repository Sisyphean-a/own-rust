//! 窗口、系统托盘与 Windows EXE 共用的同步图标。

const CANVAS: f32 = 32.0;
const BLUE: [u8; 3] = [41, 121, 219];
const STROKE_RADIUS: f32 = 1.8;
const ARROW: [[[f32; 2]; 2]; 3] = [
    [[4.5, 9.5], [27.5, 9.5]],
    [[21.5, 3.5], [27.5, 9.5]],
    [[21.5, 15.5], [27.5, 9.5]],
];

/// 按目标尺寸采样，透明底上的圆角线条在托盘小图标里也保持清晰。
pub fn rgba(size: usize) -> Vec<u8> {
    const SAMPLES: usize = 4;
    const AREA: u32 = (SAMPLES * SAMPLES) as u32;
    let scale = CANVAS / size as f32;
    let mut rgba = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let mut coverage = 0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * scale;
                    let py = (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * scale;
                    if on_arrow([px, py]) || on_arrow([CANVAS - px, CANVAS - py]) {
                        coverage += 1;
                    }
                }
            }
            rgba.extend_from_slice(&[
                BLUE[0],
                BLUE[1],
                BLUE[2],
                ((255 * coverage + AREA / 2) / AREA) as u8,
            ]);
        }
    }
    rgba
}

fn on_arrow(point: [f32; 2]) -> bool {
    ARROW
        .into_iter()
        .any(|[start, end]| near_segment(point, start, end))
}

fn near_segment([x, y]: [f32; 2], [x0, y0]: [f32; 2], [x1, y1]: [f32; 2]) -> bool {
    let (dx, dy) = (x1 - x0, y1 - y0);
    let t = (((x - x0) * dx + (y - y0) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    let (a, b) = (x - x0 - t * dx, y - y0 - t * dy);
    a * a + b * b <= STROKE_RADIUS * STROKE_RADIUS
}
