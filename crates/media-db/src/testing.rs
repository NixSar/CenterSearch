//! What the unit tests share.

use std::sync::atomic::AtomicBool;

use zeroize::Zeroizing;

use crate::blocks::At;
use crate::crypt::{Cost, Secret};
use crate::records::{Area, Image, Line, TagRecord, TextRecord, VectorKind, VectorRecord};
use crate::store::Tab;
use crate::{CategoryScore, Hit, ImageId, MediaDb, PassEnd, Wanted};

/// Argon2id with little memory, for the tests' speed.
pub const QUICK: Cost = Cost { kib: 64, passes: 1 };

pub fn secret() -> Secret {
    Secret::store(Zeroizing::new([7; 32]))
}

/// An unlocked store in memory.
pub fn db() -> MediaDb {
    let db = MediaDb::in_memory().unwrap();
    db.init(&secret(), QUICK).unwrap();
    db
}

pub fn image(path: &str, size: u64, modified: i64) -> Image {
    Image {
        path: path.into(),
        size,
        modified,
    }
}

pub fn roots() -> Vec<String> {
    vec!["/photos".to_string()]
}

/// One pass over these images; what is under `/photos` and not among
/// them is removed.
pub fn pass(db: &MediaDb, images: &[Image]) -> PassEnd {
    let mut pass = db.pass();
    for image in images {
        pass.see(image).unwrap();
    }
    pass.finish(Some(&roots())).unwrap()
}

/// Adds one image and gives its number.
pub fn add(db: &MediaDb, path: &str) -> ImageId {
    let mut pass = db.pass();
    pass.see(&image(path, 10, 20)).unwrap();
    pass.finish(None).unwrap();
    db.id_of(path).unwrap().unwrap()
}

pub fn text(model: &str, text: &str) -> TextRecord {
    TextRecord {
        model: model.into(),
        text: text.into(),
        boxes: vec![Line {
            x: 0.2,
            y: 0.4,
            width: 0.6,
            height: 0.8,
            text: text.chars().take(8).collect(),
        }],
    }
}

pub fn tags(model: &str, categories: &[(&str, f32)], description: &str) -> TagRecord {
    TagRecord {
        model: model.into(),
        categories: categories
            .iter()
            .map(|(category, score)| CategoryScore {
                category: (*category).into(),
                score: *score,
            })
            .collect(),
        description: description.into(),
    }
}

pub fn vector(kind: VectorKind, first: f32) -> VectorRecord {
    VectorRecord {
        kind,
        model: "m".into(),
        numbers: vec![first, 0.5, 0.25],
        area: match kind {
            VectorKind::Image => None,
            VectorKind::Face => Some(Area {
                x: 0.1,
                y: 0.1,
                width: 0.2,
                height: 0.2,
            }),
        },
    }
}

/// Changes a byte of a sealed block.
pub fn damage(db: &MediaDb, tab: &Tab, at: At) {
    let mut key = at.key().to_vec();
    key.extend([0, 0]);
    let mut sealed = db.raw(tab.def, &key).unwrap();
    let last = sealed.len() - 1;
    sealed[last] ^= 1;
    db.raw_put(tab.def, &key, &sealed);
}

/// The files whose text holds the needle, by number.
pub fn holding(db: &MediaDb, needle: &str) -> Vec<Hit> {
    let wanted = Wanted {
        folded: needle.into(),
        plain: true,
        ..Wanted::default()
    };
    db.find_texts(&[vec![wanted]], &AtomicBool::new(false))
        .unwrap()
        .unwrap()
}
