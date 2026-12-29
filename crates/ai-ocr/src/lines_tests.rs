use image::{Rgb, RgbImage};

use super::*;

/// A map of `w` by `h` where `inside` says which pixels are text, at
/// `value`.
fn map(w: usize, h: usize, value: f32, inside: impl Fn(f32, f32) -> bool) -> Tensor {
    let mut data = vec![0.0; w * h];
    for y in 0..h {
        for x in 0..w {
            if inside(x as f32, y as f32) {
                data[y * w + x] = value;
            }
        }
    }
    Tensor {
        width: w,
        height: h,
        channels: 1,
        data,
    }
}

fn near(a: f32, b: f32, by: f32) -> bool {
    (a - b).abs() <= by
}

#[test]
fn the_model_gets_no_side_over_the_limit_and_multiples_of_32() {
    assert_eq!(model_size(1920, 1080), (960, 544));
    assert_eq!(model_size(100, 50), (96, 64));
    assert_eq!(model_size(10, 10), (32, 32));
    assert_eq!(model_size(960, 960), (960, 960));
}

#[test]
fn a_straight_area_becomes_a_widened_rectangle_in_the_pictures_pixels() {
    let bar = map(64, 32, 0.9, |x, y| {
        (10.0..=40.0).contains(&x) && (10.0..=15.0).contains(&y)
    });
    let lines = find(&bar, (128, 64));
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = lines[0];
    assert!(
        near(line.center.0, 51.0, 0.5) && near(line.center.1, 26.0, 0.5),
        "{line:?}"
    );
    assert!(
        near(line.size.0, 77.1, 0.5) && near(line.size.1, 27.1, 0.5),
        "{line:?}"
    );
    assert!(near(line.angle, 0.0, 0.01), "{line:?}");
}

#[test]
fn an_area_at_an_angle_keeps_its_angle() {
    let (sin, cos) = 30.0f32.to_radians().sin_cos();
    let tilted = map(120, 80, 0.9, |x, y| {
        let (dx, dy) = (x - 60.0, y - 40.0);
        (dx * cos + dy * sin).abs() <= 25.0 && (-dx * sin + dy * cos).abs() <= 4.0
    });
    let lines = find(&tilted, (120, 80));
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = lines[0];
    assert!(near(line.angle.to_degrees(), 30.0, 3.0), "{line:?}");
    assert!(
        near(line.center.0, 60.5, 1.5) && near(line.center.1, 40.5, 1.5),
        "{line:?}"
    );
    assert!((55.0..70.0).contains(&line.size.0), "{line:?}");
    assert!((14.0..24.0).contains(&line.size.1), "{line:?}");
}

#[test]
fn an_area_is_turned_only_when_it_is_much_taller_than_wide() {
    // One upright character, a little taller than wide.
    let one = map(64, 64, 0.9, |x, y| {
        (20.0..=31.0).contains(&x) && (20.0..=34.0).contains(&y)
    });
    let line = find(&one, (64, 64))[0];
    assert!(near(line.angle, 0.0, 0.01), "{line:?}");
    assert!(line.size.1 > line.size.0, "{line:?}");
    // A line that runs down the picture.
    let down = map(64, 64, 0.9, |x, y| {
        (20.0..=27.0).contains(&x) && (10.0..=50.0).contains(&y)
    });
    let line = find(&down, (64, 64))[0];
    assert!(
        near(line.angle.abs(), std::f32::consts::FRAC_PI_2, 0.01),
        "{line:?}"
    );
    assert!(line.size.0 > line.size.1, "{line:?}");
}

#[test]
fn only_a_very_tall_picture_is_looked_at_in_parts_that_overlap() {
    for (w, h) in [(1653, 2339), (1080, 2400), (2339, 1653), (100, 900)] {
        assert_eq!(parts(w, h), [(0, h)]);
    }
    let parts = parts(1080, 9000);
    assert_eq!(parts[0], (0, 2160));
    assert_eq!(parts.last(), Some(&(9000 - 2160, 2160)));
    for pair in parts.windows(2) {
        assert!(pair[0].0 + pair[0].1 >= pair[1].0 + 2160 / 4, "{pair:?}");
    }
}

#[test]
fn a_line_that_two_parts_found_is_taken_once_and_whole() {
    let line = |y: f32, height: f32| Line {
        center: (100.0, y),
        size: (150.0, height),
        angle: 0.0,
    };
    // Parts 0 to 1000 and 750 to 1750. The line at 760 is cut by the top of
    // the second, the one at 900 is whole in both, and of one at 1000 the
    // first has a thin strip that does not reach its edge.
    let first = vec![
        line(100.0, 30.0),
        line(760.0, 30.0),
        line(900.0, 30.0),
        line(990.0, 9.0),
    ];
    let second = vec![
        line(12.0, 24.0),
        line(150.0, 30.0),
        line(255.0, 30.0),
        line(600.0, 30.0),
    ];
    let joined = join(vec![(0, 1000, first), (750, 1000, second)], 1750);
    let mut places: Vec<(f32, f32)> = joined.iter().map(|l| (l.center.1, l.size.1)).collect();
    places.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(
        places,
        [100.0, 760.0, 900.0, 1005.0, 1350.0].map(|y| (y, 30.0))
    );
}

#[test]
fn two_areas_are_two_lines_and_weak_or_tiny_ones_are_none() {
    let two = map(64, 64, 0.9, |x, y| {
        (5.0..=50.0).contains(&x) && ((5.0..=10.0).contains(&y) || (30.0..=35.0).contains(&y))
    });
    assert_eq!(find(&two, (64, 64)).len(), 2);
    let weak = map(64, 32, 0.4, |x, y| {
        (10.0..=40.0).contains(&x) && (10.0..=15.0).contains(&y)
    });
    assert!(find(&weak, (64, 32)).is_empty());
    let tiny = map(64, 32, 0.9, |x, y| {
        (10.0..=11.0).contains(&x) && (10.0..=11.0).contains(&y)
    });
    assert!(find(&tiny, (64, 32)).is_empty());
    let nothing = map(64, 32, 0.9, |_, _| false);
    assert!(find(&nothing, (64, 32)).is_empty());
}

#[test]
fn a_line_is_cut_out_along_its_own_direction() {
    const RED: Rgb<u8> = Rgb([255, 0, 0]);
    const BLUE: Rgb<u8> = Rgb([0, 0, 255]);
    let across = RgbImage::from_fn(100, 60, |x, _| if x < 50 { RED } else { BLUE });
    let line = Line {
        center: (50.0, 30.0),
        size: (40.0, 10.0),
        angle: 0.0,
    };
    let piece = cut(&across, &line, 10, 1000);
    assert_eq!((piece.width(), piece.height()), (40, 10));
    assert_eq!(
        (*piece.get_pixel(2, 5), *piece.get_pixel(37, 5)),
        (RED, BLUE)
    );

    // Text running down the picture: what is above comes out on the left.
    let down = RgbImage::from_fn(60, 100, |_, y| if y < 50 { RED } else { BLUE });
    let turned = Line {
        center: (30.0, 50.0),
        size: (40.0, 10.0),
        angle: std::f32::consts::FRAC_PI_2,
    };
    let piece = cut(&down, &turned, 10, 1000);
    assert_eq!(
        (*piece.get_pixel(2, 5), *piece.get_pixel(37, 5)),
        (RED, BLUE)
    );

    // A long line is no wider than allowed; a line made smaller is whole.
    let long = Line {
        size: (4000.0, 10.0),
        ..line
    };
    assert_eq!(cut(&across, &long, 10, 320).width(), 320);
    let tall = Line {
        size: (80.0, 40.0),
        ..line
    };
    assert_eq!(cut(&across, &tall, 10, 1000).width(), 20);
}

#[test]
fn the_upright_rectangle_around_a_turned_line() {
    let line = Line {
        center: (50.0, 50.0),
        size: (40.0, 10.0),
        angle: std::f32::consts::FRAC_PI_2,
    };
    let (left, top, right, bottom) = line.bounds();
    assert!(
        near(left, 45.0, 0.01) && near(right, 55.0, 0.01),
        "{left} {right}"
    );
    assert!(
        near(top, 30.0, 0.01) && near(bottom, 70.0, 0.01),
        "{top} {bottom}"
    );
}

#[test]
fn no_more_lines_than_the_limit_are_taken() {
    // 40 rows of 30 small areas: 1200.
    let many = map(30 * 16, 40 * 8, 0.9, |x, y| {
        (x as usize % 16) < 10 && (y as usize % 8) < 4
    });
    assert_eq!(find(&many, (30 * 16, 40 * 8)).len(), MAX_LINES);
}

#[test]
fn a_line_in_a_picture_squeezed_one_way_keeps_its_whole_length() {
    // A picture of 1920 by 100 goes to the model as 960 by 64.
    let bar = map(960, 64, 0.9, |x, y| {
        (100.0..=859.0).contains(&x) && (28.0..=35.0).contains(&y)
    });
    let lines = find(&bar, (1920, 100));
    assert_eq!(lines.len(), 1);
    let line = lines[0];
    let (left, _, right, _) = line.bounds();
    assert!(left <= 200.0 && right >= 1720.0, "{left} {right}");
    assert!(near(line.angle, 0.0, 0.01), "{line:?}");
    assert!((12.0..40.0).contains(&line.size.1), "{line:?}");
}
