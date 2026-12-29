use super::*;

fn text_box(text: &str) -> Line {
    Line {
        x: 0.1,
        y: 0.2,
        width: 0.3,
        height: 0.4,
        text: text.into(),
    }
}

fn text() -> TextRecord {
    TextRecord {
        model: "m".into(),
        text: "hello".into(),
        boxes: vec![text_box("hello")],
    }
}

fn tags() -> TagRecord {
    TagRecord {
        model: "m".into(),
        categories: vec![CategoryScore {
            category: "cat".into(),
            score: 0.5,
        }],
        description: "a cat".into(),
    }
}

fn vector() -> VectorRecord {
    VectorRecord {
        kind: VectorKind::Face,
        model: "m".into(),
        numbers: vec![0.5; 8],
        area: Some(Area {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }),
    }
}

#[test]
fn records_within_the_limits_pass() {
    let image = Image {
        path: "C:\\a\\b.png".into(),
        size: 1,
        modified: 2,
    };
    assert!(image.check().is_ok());
    assert!(text().check().is_ok());
    assert!(tags().check().is_ok());
    assert!(vector().check().is_ok());
    let mut full = text();
    full.text = "a".repeat(MAX_WORK_TEXT);
    full.boxes = vec![text_box(&"b".repeat(MAX_BOX_TEXT)); MAX_TEXT_BOXES];
    assert!(full.check().is_ok());
    let mut full = vector();
    full.numbers = vec![0.0; MAX_VECTOR];
    assert!(full.check().is_ok());
}

#[test]
fn an_image_is_refused_over_its_limits() {
    let empty = Image {
        path: String::new(),
        size: 0,
        modified: 0,
    };
    assert!(empty.check().is_err());
    let long = Image {
        path: "a".repeat(MAX_PATH + 1),
        size: 0,
        modified: 0,
    };
    assert!(long.check().is_err());
}

#[test]
fn text_is_refused_over_its_limits() {
    let mut r = text();
    r.text = "a".repeat(MAX_WORK_TEXT + 1);
    assert!(r.check().is_err());
    let mut r = text();
    r.boxes = vec![text_box("b"); MAX_TEXT_BOXES + 1];
    assert!(r.check().is_err());
    let mut r = text();
    r.boxes = vec![text_box(&"b".repeat(MAX_BOX_TEXT + 1))];
    assert!(r.check().is_err());
    let mut r = text();
    r.boxes[0].x = 1.5;
    assert!(r.check().is_err());
    let mut r = text();
    r.boxes[0].height = f32::NAN;
    assert!(r.check().is_err());
    let mut r = text();
    r.model = "m".repeat(MAX_LABEL + 1);
    assert!(r.check().is_err());
    let mut r = text();
    r.model = String::new();
    assert!(r.check().is_err());
}

#[test]
fn categories_are_refused_over_their_limits() {
    let one = CategoryScore {
        category: "c".into(),
        score: 0.1,
    };
    let mut r = tags();
    r.categories = vec![one.clone(); MAX_CATEGORIES + 1];
    assert!(r.check().is_err());
    let mut r = tags();
    r.categories[0].category = "c".repeat(MAX_LABEL + 1);
    assert!(r.check().is_err());
    let mut r = tags();
    r.categories[0].category = String::new();
    assert!(r.check().is_err());
    let mut r = tags();
    r.categories[0].score = 1.01;
    assert!(r.check().is_err());
    let mut r = tags();
    r.description = "d".repeat(MAX_MESSAGE + 1);
    assert!(r.check().is_err());
}

#[test]
fn a_vector_is_refused_over_its_limits() {
    let mut r = vector();
    r.numbers = vec![0.0; MAX_VECTOR + 1];
    assert!(r.check().is_err());
    let mut r = vector();
    r.numbers = Vec::new();
    assert!(r.check().is_err());
    let mut r = vector();
    r.numbers[0] = f32::INFINITY;
    assert!(r.check().is_err());
    let mut r = vector();
    r.area = Some(Area {
        x: -0.1,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    });
    assert!(r.check().is_err());
    // A face says where it is; a whole image does not.
    let mut r = vector();
    r.area = None;
    assert!(r.check().is_err());
    let mut r = vector();
    r.kind = VectorKind::Image;
    assert!(r.check().is_err());
}
