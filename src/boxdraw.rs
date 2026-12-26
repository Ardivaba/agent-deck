//! Box-drawing and block characters painted as geometry, so borders and logos join without seams.

use eframe::egui::{Color32, Mesh, Pos2, Rect, Shape, Stroke, pos2};

/// Paint `c` into `cell`. Returns false if the font should draw it instead.
pub fn draw(c: char, cell: Rect, color: Color32, px: f32, mesh: &mut Mesh, shapes: &mut Vec<Shape>) -> bool {
    match c {
        '\u{2500}'..='\u{257f}' => lines(c, cell, color, px, mesh, shapes),
        '\u{2580}'..='\u{259f}' => blocks(c, cell, color, mesh),
        // Powerline separators must fill the cell to join the colored segment next to them.
        '\u{e0b0}' => triangle([cell.left_top(), cell.right_center(), cell.left_bottom()], color, mesh),
        '\u{e0b2}' => triangle([cell.right_top(), cell.left_center(), cell.right_bottom()], color, mesh),
        _ => false,
    }
}

fn triangle(points: [Pos2; 3], color: Color32, mesh: &mut Mesh) -> bool {
    let first = mesh.vertices.len() as u32;
    for p in points {
        mesh.colored_vertex(p, color);
    }
    mesh.add_triangle(first, first + 1, first + 2);
    true
}

fn blocks(c: char, r: Rect, color: Color32, mesh: &mut Mesh) -> bool {
    let mut fill = |x0: f32, y0: f32, x1: f32, y1: f32, color| {
        let at = |x: f32, y: f32| pos2(r.min.x + r.width() * x, r.min.y + r.height() * y);
        mesh.add_colored_rect(Rect::from_min_max(at(x0, y0), at(x1, y1)), color);
    };
    let n = c as u32;
    match n {
        0x2580 => fill(0.0, 0.0, 1.0, 0.5, color),
        0x2581..=0x2588 => fill(0.0, 1.0 - (n - 0x2580) as f32 / 8.0, 1.0, 1.0, color),
        0x2589..=0x258f => fill(0.0, 0.0, (0x2590 - n) as f32 / 8.0, 1.0, color),
        0x2590 => fill(0.5, 0.0, 1.0, 1.0, color),
        0x2591..=0x2593 => fill(0.0, 0.0, 1.0, 1.0, color.gamma_multiply((n - 0x2590) as f32 * 0.25)),
        0x2594 => fill(0.0, 0.0, 1.0, 0.125, color),
        0x2595 => fill(0.875, 0.0, 1.0, 1.0, color),
        _ => {
            // Bits: upper left, upper right, lower left, lower right.
            let quads = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(n - 0x2596) as usize];
            for (bit, x, y) in [(1, 0.0, 0.0), (2, 0.5, 0.0), (4, 0.0, 0.5), (8, 0.5, 0.5)] {
                if quads & bit != 0 {
                    fill(x, y, x + 0.5, y + 0.5, color);
                }
            }
        }
    }
    true
}

fn lines(c: char, r: Rect, color: Color32, px: f32, mesh: &mut Mesh, shapes: &mut Vec<Shape>) -> bool {
    // From the row height in whole pixels: cell widths vary by a pixel, and lines must not.
    let thin = ((r.height() / px).round() / 14.0).round().max(1.0) * px;
    let snap = |v: f32| (v / px).round() * px;
    // Top-left corner of the junction square shared by all thin lines.
    let (cx, cy) = (snap(r.center().x - thin / 2.0), snap(r.center().y - thin / 2.0));

    // Arms as up, right, down, left; 1 is light and 2 heavy.
    let arms: [u8; 4] = match c {
        '─' => [0, 1, 0, 1],
        '━' => [0, 2, 0, 2],
        '│' => [1, 0, 1, 0],
        '┃' => [2, 0, 2, 0],
        '┌' => [0, 1, 1, 0],
        '┐' => [0, 0, 1, 1],
        '└' => [1, 1, 0, 0],
        '┘' => [1, 0, 0, 1],
        '├' => [1, 1, 1, 0],
        '┤' => [1, 0, 1, 1],
        '┬' => [0, 1, 1, 1],
        '┴' => [1, 1, 0, 1],
        '┼' => [1, 1, 1, 1],
        '┏' => [0, 2, 2, 0],
        '┓' => [0, 0, 2, 2],
        '┗' => [2, 2, 0, 0],
        '┛' => [2, 0, 0, 2],
        '┣' => [2, 2, 2, 0],
        '┫' => [2, 0, 2, 2],
        '┳' => [0, 2, 2, 2],
        '┻' => [2, 2, 0, 2],
        '╋' => [2, 2, 2, 2],
        '╴' => [0, 0, 0, 1],
        '╵' => [1, 0, 0, 0],
        '╶' => [0, 1, 0, 0],
        '╷' => [0, 0, 1, 0],
        '╭' | '╮' | '╯' | '╰' => {
            let mid = pos2(cx + thin / 2.0, cy + thin / 2.0);
            let radius = r.width() / 2.0;
            let sx = if matches!(c, '╭' | '╰') { 1.0 } else { -1.0 };
            let sy = if matches!(c, '╭' | '╮') { 1.0 } else { -1.0 };
            let center: Pos2 = pos2(mid.x + sx * radius, mid.y + sy * radius);
            let mut points = vec![pos2(mid.x, if sy > 0.0 { r.max.y } else { r.min.y })];
            for i in 0..=8 {
                let a = i as f32 / 8.0 * std::f32::consts::FRAC_PI_2;
                points.push(pos2(center.x - sx * radius * a.cos(), center.y - sy * radius * a.sin()));
            }
            points.push(pos2(if sx > 0.0 { r.max.x } else { r.min.x }, mid.y));
            shapes.push(Shape::line(points, Stroke::new(thin, color)));
            return true;
        }
        _ => return false,
    };
    for (i, weight) in arms.into_iter().enumerate() {
        if weight == 0 {
            continue;
        }
        let grow = if weight == 2 { thin } else { 0.0 };
        let (x0, y0) = (cx - grow / 2.0, cy - grow / 2.0);
        let (x1, y1) = (cx + thin + grow / 2.0, cy + thin + grow / 2.0);
        let rect = match i {
            0 => Rect::from_min_max(pos2(x0, r.min.y), pos2(x1, y1)),
            1 => Rect::from_min_max(pos2(x0, y0), pos2(r.max.x, y1)),
            2 => Rect::from_min_max(pos2(x0, y0), pos2(x1, r.max.y)),
            _ => Rect::from_min_max(pos2(r.min.x, y0), pos2(x1, y1)),
        };
        mesh.add_colored_rect(rect, color);
    }
    true
}
