// SPDX-License-Identifier: AGPL-3.0-or-later

//! A drawing saved with its pictures kept elsewhere (#935, SPEC §10): the
//! desktop recovery copy holds a short stand-in for each picture, and for
//! each SVG source, giving the name it is kept under and its length. Only
//! [`crate::file::load_stored`] reads stand-ins back; to a plain load a
//! picture's stand-in is not a picture, and the file is refused.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::ids::LayerId;
use crate::image::{MAX_IMAGE_BYTES, RefImage};

const PREFIX: &str = "locus-stored:";

/// Something to keep beside the copy.
#[derive(Debug, Clone)]
pub enum Stored {
    /// A picture's file.
    Picture(Arc<[u8]>),
    /// The SVG a picture was drawn from (#682).
    Svg(Arc<str>),
}

impl Stored {
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        match self {
            Stored::Picture(b) => b,
            Stored::Svg(t) => t.as_bytes(),
        }
    }

    /// The very same data in memory, not merely equal. Whoever keeps `self`
    /// keeps the data alive, so its address can't be given to another.
    #[must_use]
    pub fn is(&self, other: &Stored) -> bool {
        match (self, other) {
            (Stored::Picture(a), Stored::Picture(b)) => Arc::ptr_eq(a, b),
            (Stored::Svg(a), Stored::Svg(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// What was not there when a copy was read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Missing {
    /// Pictures left out: their layers stay, empty.
    pub pictures: usize,
    /// Pictures kept without their SVG, so at normal quality.
    pub sources: usize,
}

impl Missing {
    #[must_use]
    pub fn any(self) -> bool {
        self != Self::default()
    }
}

fn stand_in(len: usize, name: &str) -> String {
    format!("{PREFIX}{len}:{name}")
}

/// Put a stand-in where each picture and SVG source was, under the name
/// `keep` gives it.
pub(crate) fn take_out<E>(
    images: &mut BTreeMap<LayerId, RefImage>,
    keep: &mut dyn FnMut(Stored) -> Result<String, E>,
) -> Result<(), E> {
    for image in images.values_mut() {
        let len = image.data.len();
        let name = keep(Stored::Picture(Arc::clone(&image.data)))?;
        image.data = Arc::from(stand_in(len, &name).into_bytes());
        if let Some(svg) = image.svg.take() {
            let len = svg.len();
            let name = keep(Stored::Svg(svg))?;
            image.svg = Some(Arc::from(stand_in(len, &name)));
        }
    }
    Ok(())
}

/// What a stand-in stands for, checked against its length. `None` where it
/// is not there, is cut short or has grown.
fn read(text: &str, fetch: &dyn Fn(&str) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    let (len, name) = text.strip_prefix(PREFIX)?.split_once(':')?;
    let len: usize = len.parse().ok().filter(|n| *n <= MAX_IMAGE_BYTES)?;
    fetch(name).filter(|bytes| bytes.len() == len)
}

/// Fill the stand-ins back in. A picture that can't be had, or is no longer
/// one, is left out rather than losing the drawing. Data that is no
/// stand-in is left as it is.
pub(crate) fn put_back(
    images: &mut BTreeMap<LayerId, RefImage>,
    fetch: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Missing {
    let mut missing = Missing::default();
    images.retain(|_, image| {
        if image.data.starts_with(PREFIX.as_bytes()) {
            let Some(data) = std::str::from_utf8(&image.data)
                .ok()
                .and_then(|t| read(t, fetch))
            else {
                missing.pictures += 1;
                return false;
            };
            image.data = Arc::from(data);
        }
        if image.svg.as_deref().is_some_and(|t| t.starts_with(PREFIX)) {
            image.svg = image
                .svg
                .as_deref()
                .and_then(|t| read(t, fetch))
                .and_then(|b| String::from_utf8(b).ok())
                .map(Arc::from);
            missing.sources += usize::from(image.svg.is_none());
        }
        let good = image.validate().is_ok();
        missing.pictures += usize::from(!good);
        good
    });
    missing
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::document::Document;
    use crate::file::{load, load_stored, save, save_stored};

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2"/>"#;

    fn with_picture() -> Document {
        let mut doc = load(&save(&Document::new()).unwrap()).unwrap();
        let mut ed = crate::Editor::new(std::mem::take(&mut doc));
        let layer = LayerId::new(ed.document().next_id());
        ed.apply(&crate::Command::Compound {
            label: "Import".to_owned(),
            commands: vec![
                crate::Command::AddLayer {
                    name: "p.png".to_owned(),
                    colour: crate::reference::REFERENCE_COLOUR,
                    operation: crate::operation::Operation::Reference,
                },
                crate::Command::AddImage {
                    layer,
                    image: Box::new(RefImage {
                        svg: Some(Arc::from(SVG)),
                        ..crate::image::tiny_png()
                    }),
                },
            ],
        })
        .unwrap();
        ed.into_document()
    }

    /// The copy, and what was kept under each name.
    fn stored() -> (String, Vec<(String, Vec<u8>)>) {
        let mut kept = Vec::new();
        let text = save_stored(with_picture(), &mut |what| {
            let name = format!("{}", kept.len());
            kept.push((name.clone(), what.bytes().to_vec()));
            Ok(name)
        })
        .unwrap();
        (text, kept)
    }

    fn read(text: &str, kept: &[(String, Vec<u8>)]) -> (Document, Missing) {
        let (doc, _, missing) = load_stored(text, &|_| true, &|name| {
            kept.iter().find(|k| k.0 == name).map(|k| k.1.clone())
        })
        .unwrap();
        (doc, missing)
    }

    #[test]
    fn what_was_taken_out_comes_back_byte_for_byte() {
        let (text, kept) = stored();
        assert_eq!(kept.len(), 2);
        assert!(!text.contains("<svg"));
        let (doc, missing) = read(&text, &kept);
        assert!(!missing.any());
        assert_eq!(save(&doc).unwrap(), save(&with_picture()).unwrap());
    }

    /// Only the stored load follows a stand-in.
    #[test]
    fn a_plain_load_refuses_a_stand_in() {
        assert!(load(&stored().0).is_err());
    }

    #[test]
    fn a_lost_picture_costs_only_itself() {
        let (text, kept) = stored();
        let layers = with_picture().layers().len();
        let mut cut = kept.clone();
        cut[0].1.pop();
        let mut spoilt = kept.clone();
        spoilt[0].1.fill(0);
        for kept in [vec![kept[1].clone()], cut, spoilt] {
            let (doc, missing) = read(&text, &kept);
            assert_eq!((missing.pictures, missing.sources), (1, 0));
            assert!(doc.images().is_empty());
            assert_eq!(doc.layers().len(), layers);
        }
        let (doc, missing) = read(&text, &kept[..1]);
        assert_eq!((missing.pictures, missing.sources), (0, 1));
        assert!(doc.images().values().all(|i| i.svg.is_none()));
    }
}
