// SPDX-License-Identifier: AGPL-3.0-or-later

//! How layers look and act on one another (#459, ADR 0019 decision 6):
//! blend mode and opacity (visual only), and links that change regions.
//!
//! **Cut by:** layer L's regions are divided by the curves of the layers it
//! lists (or of every layer, with the document's **Layers interact**). The
//! pieces still belong to L and take L's fills. **Knocked out by:** the
//! closed areas of the layers it lists are taken away from L's fills, on
//! the canvas, in export and from Engrave hatching. Links are directional.

use locus_region::{Area, BoolOp, Region, RegionKey};
use serde::{Deserialize, Serialize};

use crate::document::Document;
use crate::error::DocError;
use crate::ids::{EntityId, LayerId};
use crate::region_fill::RegionFill;

/// How a layer's fills and strokes combine with what is under them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl BlendMode {
    pub const ALL: [BlendMode; 12] = [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ];

    /// Its name for the user; also PDF's name for it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            BlendMode::Normal => "Normal",
            BlendMode::Multiply => "Multiply",
            BlendMode::Screen => "Screen",
            BlendMode::Overlay => "Overlay",
            BlendMode::Darken => "Darken",
            BlendMode::Lighten => "Lighten",
            BlendMode::Difference => "Difference",
            BlendMode::Exclusion => "Exclusion",
            BlendMode::Hue => "Hue",
            BlendMode::Saturation => "Saturation",
            BlendMode::Color => "Color",
            BlendMode::Luminosity => "Luminosity",
        }
    }

    /// serde's `skip_serializing_if`.
    #[must_use]
    pub fn is_normal(&self) -> bool {
        *self == BlendMode::Normal
    }
}

pub(crate) const fn opaque() -> f64 {
    1.0
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's signature
pub(crate) fn is_opaque(v: &f64) -> bool {
    *v == 1.0
}

/// The layers that act on a layer's regions. Sorted, without repeats.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RegionLinks {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut_by: Vec<LayerId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub knockout_by: Vec<LayerId>,
}

impl RegionLinks {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cut_by.is_empty() && self.knockout_by.is_empty()
    }

    /// Does it name `layer`?
    #[must_use]
    pub fn names(&self, layer: LayerId) -> bool {
        self.cut_by.contains(&layer) || self.knockout_by.contains(&layer)
    }

    /// These links in order and without repeats.
    #[must_use]
    pub fn sorted(mut self) -> Self {
        for v in [&mut self.cut_by, &mut self.knockout_by] {
            v.sort_unstable();
            v.dedup();
        }
        self
    }

    /// These links without `layer`.
    #[must_use]
    pub fn without(mut self, layer: LayerId) -> Self {
        self.cut_by.retain(|l| *l != layer);
        self.knockout_by.retain(|l| *l != layer);
        self
    }

    /// Layer `of`'s links are untrusted: every layer must exist, and not be
    /// the layer itself.
    ///
    /// # Errors
    /// [`DocError::UnknownLayer`] or [`DocError::Invalid`].
    pub(crate) fn check(&self, doc: &Document, of: LayerId) -> Result<(), DocError> {
        for v in [&self.cut_by, &self.knockout_by] {
            if !v.windows(2).all(|w| w[0] < w[1]) {
                return Err(DocError::Invalid(
                    "layer links must be in order, without repeats".to_owned(),
                ));
            }
            for l in v {
                if *l == of {
                    return Err(DocError::Invalid(
                        "a layer can't cut or knock out itself".to_owned(),
                    ));
                }
                if doc.layer(*l).is_none() {
                    return Err(DocError::UnknownLayer(*l));
                }
            }
        }
        Ok(())
    }
}

/// A layer opacity is untrusted.
///
/// # Errors
/// [`DocError::BadValue`] outside `0..=1`.
pub(crate) fn check_opacity(v: f64) -> Result<(), DocError> {
    if v.is_finite() && (0.0..=1.0).contains(&v) {
        Ok(())
    } else {
        Err(DocError::BadValue {
            what: "layer opacity",
            value: v,
        })
    }
}

impl Document {
    /// Whether every layer cuts every other layer's regions (#459).
    #[must_use]
    pub fn layers_interact(&self) -> bool {
        self.layers_interact
    }

    /// The layers whose curves divide `layer`'s regions.
    #[must_use]
    pub fn cutters(&self, layer: LayerId) -> Vec<LayerId> {
        if self.layers_interact {
            return self
                .layers()
                .keys()
                .copied()
                .filter(|l| *l != layer)
                .collect();
        }
        self.layer(layer)
            .map_or_else(Vec::new, |l| l.regions.cut_by.clone())
    }
}

/// The layer a region key names: keys of regions that another layer's curves
/// bound carry their own layer's ID too, as two layers' pieces may have the
/// same curves round them. (Layers and entities share one ID counter, so an
/// ID is never both.)
#[must_use]
pub fn tagged_layer(doc: &Document, key: &RegionKey) -> Option<LayerId> {
    key.bounds
        .iter()
        .map(|b| LayerId::new(*b))
        .find(|l| doc.layer(*l).is_some())
}

/// `key` naming `layer` as well, if one of its curves is another layer's.
pub(crate) fn tag(doc: &Document, mut key: RegionKey, layer: LayerId) -> RegionKey {
    let foreign = key.bounds.iter().any(|b| {
        doc.entity(EntityId::new(*b))
            .is_none_or(|e| e.layer != layer)
    });
    if foreign {
        key.bounds.push(layer.get());
        key.bounds.sort_unstable();
    }
    key
}

fn area(r: &Region) -> Area {
    Area {
        loops: std::iter::once(&r.outer).chain(&r.holes).cloned().collect(),
    }
}

/// `layer`'s knockouts among `regions`: the closed areas its links take
/// away from its fills.
#[must_use]
pub fn knockouts<'a>(doc: &Document, layer: LayerId, regions: &'a [Region]) -> Vec<&'a Region> {
    let by = match doc.layer(layer) {
        Some(l) if !l.regions.knockout_by.is_empty() => &l.regions.knockout_by,
        _ => return Vec::new(),
    };
    regions
        .iter()
        .filter(|r| crate::regions::layer_of(doc, r).is_some_and(|l| by.contains(&l)))
        .collect()
}

/// What is left to paint of each filled region after the letters cut out of
/// it (`cut`, [`crate::text_regions::cut_out`]) and its layer's knockouts;
/// `None` where nothing is taken away. One entry per region.
#[must_use]
pub fn knocked_out(
    doc: &Document,
    regions: &[Region],
    fills: &[Option<RegionFill>],
    cut: &[Option<Area>],
) -> Vec<Option<Area>> {
    let mut by_layer: std::collections::BTreeMap<LayerId, Vec<&Region>> =
        std::collections::BTreeMap::new();
    // A result that fills over its holes is painted, and knocks out, as
    // though it had none (#870).
    let covering = crate::holes::covering(doc, regions);
    let covered = |r: &Region| {
        let i = regions.binary_search_by(|o| o.key.cmp(&r.key)).ok()?;
        covering.get(&i)
    };
    regions
        .iter()
        .zip(fills)
        .enumerate()
        .map(|(i, (r, f))| {
            f.as_ref()?.painted()?;
            let layer = crate::regions::layer_of(doc, r)?;
            let outs = by_layer
                .entry(layer)
                .or_insert_with(|| knockouts(doc, layer, regions));
            let b = r.outer.bbox()?;
            let mut left: Option<Area> = cut.get(i).cloned().flatten();
            if let Some(all) = covering.get(&i) {
                left = Some(match left {
                    // Less the letters cut out of it, as before.
                    Some(c) => locus_region::boolean(
                        all,
                        &locus_region::boolean(&area(r), &c, BoolOp::Subtract),
                        BoolOp::Subtract,
                    ),
                    None => all.clone(),
                });
            }
            for k in outs.iter() {
                let apart = k.outer.bbox().is_none_or(|c| {
                    c.max.x <= b.min.x
                        || c.min.x >= b.max.x
                        || c.max.y <= b.min.y
                        || c.min.y >= b.max.y
                });
                if apart {
                    continue;
                }
                let from = left.take().unwrap_or_else(|| area(r));
                let out = covered(k).cloned().unwrap_or_else(|| area(k));
                left = Some(locus_region::boolean(&from, &out, BoolOp::Subtract));
            }
            left
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::command::Command;
    use crate::operation::Operation;
    use crate::solve::Sketcher;
    use locus_geom::Vec2;

    const L1: LayerId = Document::default_layer();

    fn add_layer(sk: &mut Sketcher, name: &str) -> LayerId {
        sk.apply(&Command::AddLayer {
            name: name.to_owned(),
            colour: [0, 0, 0],
            operation: Operation::Draw,
        })
        .unwrap()
        .layers[0]
    }

    fn rect(sk: &mut Sketcher, layer: LayerId, lo: (f64, f64), hi: (f64, f64)) -> Vec<EntityId> {
        let mut add = |geom| {
            sk.apply(&Command::AddEntity {
                layer,
                construction: false,
                geom,
                style: Default::default(),
            })
            .unwrap()
            .entities[0]
        };
        let p: Vec<_> = [(lo.0, lo.1), (hi.0, lo.1), (hi.0, hi.1), (lo.0, hi.1)]
            .into_iter()
            .map(|(x, y)| {
                add(crate::entity::Geom::Point {
                    pos: Vec2::new(x, y),
                })
            })
            .collect();
        (0..4)
            .map(|i| {
                add(crate::entity::Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                })
            })
            .collect()
    }

    /// A 10 × 10 square on layer 1 and another, shifted by (5, 5), on a
    /// second layer.
    fn crossed() -> (Sketcher, LayerId) {
        let mut sk = Sketcher::new(Document::new());
        let l2 = add_layer(&mut sk, "Two");
        rect(&mut sk, L1, (0.0, 0.0), (10.0, 10.0));
        rect(&mut sk, l2, (5.0, 5.0), (15.0, 15.0));
        (sk, l2)
    }

    fn areas(sk: &Sketcher, layer: LayerId) -> Vec<f64> {
        let mut a: Vec<f64> = sk
            .regions()
            .iter()
            .filter(|r| crate::regions::layer_of(sk.document(), r) == Some(layer))
            .map(Region::area)
            .collect();
        a.sort_by(f64::total_cmp);
        a
    }

    fn near(a: &[f64], b: &[f64]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
    }

    fn link(sk: &mut Sketcher, id: LayerId, cut: &[LayerId], knock: &[LayerId]) {
        sk.apply(&Command::SetLayerRegions {
            id,
            links: RegionLinks {
                cut_by: cut.to_vec(),
                knockout_by: knock.to_vec(),
            },
        })
        .unwrap();
    }

    fn fill(sk: &mut Sketcher, layer: LayerId) {
        let keys: Vec<RegionKey> = sk
            .regions()
            .iter()
            .filter(|r| crate::regions::layer_of(sk.document(), r) == Some(layer))
            .map(|r| r.key.clone())
            .collect();
        sk.apply(&Command::SetRegionFill {
            regions: keys,
            fill: Some(RegionFill::colour([9, 9, 9])),
        })
        .unwrap();
    }

    /// Off by default (#457); one way with Cut by; both ways with Layers
    /// interact. Keys stay unique, and undo is one step.
    #[test]
    fn layers_cut_one_another_only_when_asked() {
        let (mut sk, l2) = crossed();
        assert!(near(&areas(&sk, L1), &[100.0]) && near(&areas(&sk, l2), &[100.0]));
        link(&mut sk, L1, &[l2], &[]);
        assert!(near(&areas(&sk, L1), &[25.0, 75.0]), "{:?}", areas(&sk, L1));
        assert!(near(&areas(&sk, l2), &[100.0]), "directional");
        sk.apply(&Command::SetLayersInteract { on: true }).unwrap();
        assert!(near(&areas(&sk, l2), &[25.0, 75.0]));
        let mut keys: Vec<_> = sk.regions().iter().map(|r| &r.key).collect();
        let n = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), n);
        sk.undo().unwrap();
        assert!(near(&areas(&sk, l2), &[100.0]));
        sk.undo().unwrap();
        assert!(near(&areas(&sk, L1), &[100.0]));
    }

    /// A fill survives being cut, and the link going again; a shape wholly
    /// inside makes a piece of its own.
    #[test]
    fn fills_survive_cutting() {
        let (mut sk, l2) = crossed();
        fill(&mut sk, L1);
        link(&mut sk, L1, &[l2], &[]);
        let painted = |sk: &Sketcher| {
            sk.regions()
                .iter()
                .zip(sk.region_fills())
                .filter(|(_, f)| f.is_some())
                .map(|(r, _)| r.area())
                .sum::<f64>()
        };
        assert!((painted(&sk) - 100.0).abs() < 1e-9);
        link(&mut sk, L1, &[], &[]);
        assert!((painted(&sk) - 100.0).abs() < 1e-9);
        let mut sk = Sketcher::new(Document::new());
        let l2 = add_layer(&mut sk, "Two");
        rect(&mut sk, L1, (0.0, 0.0), (10.0, 10.0));
        rect(&mut sk, l2, (4.0, 4.0), (6.0, 6.0));
        rect(&mut sk, l2, (40.0, 4.0), (60.0, 6.0));
        link(&mut sk, L1, &[l2], &[]);
        assert!(near(&areas(&sk, L1), &[4.0, 96.0]), "{:?}", areas(&sk, L1));
        assert!(near(&areas(&sk, l2), &[4.0, 40.0]));
    }

    /// The knocking-out layer's closed areas leave the fill; the regions
    /// themselves, and other layers' fills, are unchanged.
    #[test]
    fn knockouts_take_areas_out_of_fills() {
        let (mut sk, l2) = crossed();
        fill(&mut sk, L1);
        fill(&mut sk, l2);
        link(&mut sk, L1, &[], &[l2]);
        assert!(near(&areas(&sk, L1), &[100.0]));
        let left: Vec<f64> = sk
            .knocked_out()
            .iter()
            .flatten()
            .map(|a| a.loops.iter().map(locus_region::Loop::area).sum())
            .collect();
        assert!(near(&left, &[75.0]), "{left:?}");
        link(&mut sk, L1, &[], &[]);
        assert!(sk.knocked_out().iter().all(Option::is_none));
    }

    /// Deleting a layer drops the links to it in the same step, and says
    /// which layers had them.
    #[test]
    fn deleting_a_layer_drops_links_to_it() {
        let (mut sk, l2) = crossed();
        link(&mut sk, L1, &[l2], &[l2]);
        let plan = sk.document().layer_deletion(l2).unwrap();
        assert_eq!(plan.linked_from, [L1]);
        sk.apply(&Command::DeleteLayer { id: l2 }).unwrap();
        assert!(sk.document().layer(L1).unwrap().regions.is_empty());
        sk.undo().unwrap();
        assert!(sk.document().layer(L1).unwrap().regions.names(l2));
    }

    #[test]
    fn bad_links_and_opacities_are_refused() {
        let (mut sk, l2) = crossed();
        for (cut_by, knockout_by) in [
            (vec![L1], vec![]),
            (vec![], vec![L1]),
            (vec![LayerId::new(9999)], vec![]),
        ] {
            let links = RegionLinks {
                cut_by,
                knockout_by,
            };
            assert!(
                sk.apply(&Command::SetLayerRegions { id: L1, links })
                    .is_err()
            );
        }
        // Out of order and repeated: put in order.
        link(&mut sk, L1, &[l2, l2], &[]);
        assert_eq!(sk.document().layer(L1).unwrap().regions.cut_by, [l2]);
        for opacity in [-0.1, 1.1, f64::NAN] {
            let blend = BlendMode::Multiply;
            let c = Command::SetLayerBlend {
                id: L1,
                blend,
                opacity,
            };
            assert!(sk.apply(&c).is_err());
        }
        sk.apply(&Command::SetLayerBlend {
            id: L1,
            blend: BlendMode::Multiply,
            opacity: 0.5,
        })
        .unwrap();
        let l = sk.document().layer(L1).unwrap();
        assert_eq!((l.blend, l.opacity), (BlendMode::Multiply, 0.5));
        sk.undo().unwrap();
        assert!(sk.document().layer(L1).unwrap().blend.is_normal());
    }
}
