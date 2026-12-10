//! 窗口与系统托盘共用的剪贴板图标。

const EDGE: [u8; 3] = [46, 61, 82];
const TILE: [u8; 3] = [16, 24, 36];
const PAPER: [u8; 3] = [221, 235, 255];
const CLIP: [u8; 3] = [59, 130, 246];
const ARROW: [u8; 3] = [37, 86, 183];

/// 在同一个形状上按目标尺寸采样，保持托盘小图标的边缘清晰。
pub fn rgba(size: usize) -> Vec<u8> {
    const SAMPLES: usize = 4;
    let scale = 32.0 / size as f32;
    let mut rgba = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let mut coverage = 0;
            let mut rgb = [0u32; 3];
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let p = [
                        (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * scale,
                        (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * scale,
                    ];
                    if let Some(color) = sample(p) {
                        coverage += 1;
                        for (total, channel) in rgb.iter_mut().zip(color) {
                            *total += u32::from(channel);
                        }
                    }
                }
            }
            if coverage == 0 {
                rgba.extend_from_slice(&[0; 4]);
            } else {
                rgba.extend(rgb.map(|channel| ((channel + coverage / 2) / coverage) as u8));
                let area = (SAMPLES * SAMPLES) as u32;
                rgba.push(((255 * coverage + area / 2) / area) as u8);
            }
        }
    }
    rgba
}

fn sample(p: [f32; 2]) -> Option<[u8; 3]> {
    let arrows = [
        [[12.0, 14.25], [19.75, 14.25]],
        [[17.5, 12.0], [19.75, 14.25]],
        [[19.75, 14.25], [17.5, 16.5]],
        [[20.0, 20.4], [12.25, 20.4]],
        [[14.5, 18.15], [12.25, 20.4]],
        [[12.25, 20.4], [14.5, 22.65]],
    ];
    if arrows
        .into_iter()
        .any(|[start, end]| near_segment(p, start, end))
    {
        Some(ARROW)
    } else if rounded(p, [11.5, 5.0], [20.5, 10.5], 2.5) {
        Some(CLIP)
    } else if rounded(p, [7.75, 8.0], [24.25, 26.5], 3.0) {
        Some(PAPER)
    } else if rounded(p, [1.5, 1.5], [30.5, 30.5], 7.5) {
        Some(TILE)
    } else if rounded(p, [0.5, 0.5], [31.5, 31.5], 8.5) {
        Some(EDGE)
    } else {
        None
    }
}

fn rounded([x, y]: [f32; 2], [left, top]: [f32; 2], [right, bottom]: [f32; 2], r: f32) -> bool {
    let dx = x - x.clamp(left + r, right - r);
    let dy = y - y.clamp(top + r, bottom - r);
    dx * dx + dy * dy <= r * r
}

fn near_segment([x, y]: [f32; 2], [x0, y0]: [f32; 2], [x1, y1]: [f32; 2]) -> bool {
    let (dx, dy) = (x1 - x0, y1 - y0);
    let t = (((x - x0) * dx + (y - y0) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    let (a, b) = (x - x0 - t * dx, y - y0 - t * dy);
    a * a + b * b <= 1.05 * 1.05
}
