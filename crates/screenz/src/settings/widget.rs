use super::*;
pub const SIZES: [TabSize; 3] = [
    TabSize {
        width: 120,
        depth: 21,
    },
    TabSize {
        width: 150,
        depth: 26,
    },
    TabSize {
        width: 192,
        depth: 33,
    },
];
pub fn draw(p: &mut Page, c: &Config, displays: &[Screen]) {
    p.subtitle = "Size, place and colors of the tab.";
    p.preview = Some(crate::library::layout::Area::new(168, 74, 596, 86));
    p.y = 170;
    p.row(
        "Show only a strip until I point at it",
        "",
        54,
        Some((Strip, c.widget_strip)),
    );
    p.row("Size", "", 54, None);
    let n = SIZES
        .iter()
        .enumerate()
        .min_by_key(|(_, s)| (s.width - c.size.width).abs() + (s.depth - c.size.depth).abs())
        .map_or(1, |(i, _)| i);
    p.choices(&[
        (Size(0), "Small", 62, n == 0),
        (Size(1), "Medium", 76, n == 1),
        (Size(2), "Large", 62, n == 2),
    ]);
    p.row("Edge", "You can also drag the center handle.", 62, None);
    let e = c.anchor.edge;
    p.choices(&[
        (Side(Edge::Top), "Top", 54, e == Edge::Top),
        (Side(Edge::Left), "Left", 54, e == Edge::Left),
        (Side(Edge::Right), "Right", 58, e == Edge::Right),
        (Side(Edge::Bottom), "Bottom", 70, e == Edge::Bottom),
    ]);
    p.row("Display", "", 56, None);
    let selected = displays
        .iter()
        .position(|d| d.name == c.anchor.display)
        .unwrap_or(0);
    let names = (0..displays.len())
        .map(|i| {
            if i == 0 {
                "Primary".into()
            } else {
                format!("Display {}", i + 1)
            }
        })
        .collect::<Vec<_>>();
    p.choices(
        &names
            .iter()
            .enumerate()
            .map(|(i, n)| (Display(i), n.as_str(), 84, i == selected))
            .collect::<Vec<_>>(),
    );
    p.row("Colors", "Body, region, scrolling", 62, None);
    for (i, col) in [c.colors.body, c.colors.region, c.colors.scroll]
        .into_iter()
        .enumerate()
    {
        p.dot(i, col)
    }
    p.button(ResetColors, "Restore", 84);
}
