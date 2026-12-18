// Straight BGRA for PNG. The HICON bitmap needs premultiplied channels.
pub fn pixel(n: i32, x: i32, y: i32) -> u32 {
    let border = ((n + 3) / 8) as f32;
    let half_gap = ((n + 15) / 32).max(1) as f32;
    let dx = x.min(n - 1 - x) as f32 + 0.5;
    let dy = y.min(n - 1 - y) as f32 + 0.5;
    let r = n as f32 * 0.29;
    let distance = (r - dx).max(0.).hypot((r - dy).max(0.));
    let alpha = ((r - distance + 0.5).clamp(0., 1.) * 255.).round() as u8;
    if alpha == 0 {
        return 0;
    }
    let inner = (r - border - distance + 0.5).clamp(0., 1.);
    let split = (n as f32 / 2. - dx - half_gap + 0.5).clamp(0., 1.);
    let fill = if x < n / 2 { 0x5cbcdeu32 } else { 0x78ac19u32 };
    let mut color = 0x0f2238u32.to_le_bytes();
    for (c, fg) in color[..3].iter_mut().zip(fill.to_le_bytes()) {
        *c = (*c as f32 + (fg as f32 - *c as f32) * inner.min(split)).round() as u8;
    }
    color[3] = alpha;
    u32::from_le_bytes(color)
}
