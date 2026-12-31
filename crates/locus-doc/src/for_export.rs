// SPDX-License-Identifier: AGPL-3.0-or-later
//! A layer with Export on is written the same whether it is shown or hidden
//! (#1064, SPEC §6.3). The region search leaves hidden layers out, so an
//! export searches an adjusted copy of the drawing; the drawing itself, the
//! canvas and what is stored are never touched.

use crate::document::Document;
use crate::ids::LayerId;
use std::collections::BTreeSet;

/// The drawing as an export is to read it, or `None` where the drawing
/// itself will do: no hidden layer is exported, or nothing in it needs
/// regions.
///
/// In the copy every hidden layer that is exported is shown, and still does
/// nothing to a layer that was shown (§6.3): it cuts and knocks out nothing
/// there and covers nothing. Layers hidden together act on each other as
/// when shown, so their pieces are the ones their fills name; what shown
/// layers do to them is as before.
#[must_use]
pub fn for_export(doc: &Document) -> Option<Document> {
    let hidden: BTreeSet<LayerId> = doc
        .layers
        .iter()
        .filter(|(_, l)| !l.visible && l.export_enabled && l.operation.is_exportable())
        .map(|(id, _)| *id)
        .collect();
    let needed = !doc.booleans.is_empty()
        || !doc.region_fills.is_empty()
        || doc
            .layers
            .values()
            .any(|l| !l.regions.knockout_by.is_empty());
    if hidden.is_empty() || !needed {
        return None;
    }
    let mut out = doc.clone();
    // "All layers interact" would let the layers shown here cut the others:
    // written out as each layer's cutters, those on show or exported.
    if doc.layers_interact {
        for (id, layer) in &mut out.layers {
            layer.regions.cut_by = doc.cutters(*id);
            layer
                .regions
                .cut_by
                .retain(|c| hidden.contains(c) || doc.layer(*c).is_some_and(|l| l.visible));
        }
        out.layers_interact = false;
    }
    for (id, layer) in &mut out.layers {
        if doc.layer(*id).is_some_and(|l| l.visible) {
            layer.regions.cut_by.retain(|c| !hidden.contains(c));
            layer.regions.knockout_by.retain(|c| !hidden.contains(c));
        }
        if hidden.contains(id) {
            layer.visible = true;
            layer.cover_below = false;
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::command::{Command, Editor, LayerProps};
    use crate::entity::Geom;
    use crate::layer_links::RegionLinks;
    use crate::operation::OperationKind;
    use crate::region_fill::RegionFill;
    use locus_geom::Vec2;

    fn layer(ed: &mut Editor) -> LayerId {
        ed.apply(&Command::AddLayer {
            name: "more".to_owned(),
            colour: [0, 0, 0],
            operation: OperationKind::Draw.default_operation(),
        })
        .unwrap()
        .layers[0]
    }

    fn circle(ed: &mut Editor, layer: LayerId, x: f64) {
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(Geom::Point {
            pos: Vec2::new(x, 0.0),
        });
        add(Geom::Circle {
            center,
            radius: 5.0,
        });
    }

    fn set(ed: &mut Editor, id: LayerId, props: LayerProps) {
        ed.apply(&Command::SetLayerProps { id, props }).unwrap();
    }

    fn hide(ed: &mut Editor, id: LayerId) {
        let props = LayerProps {
            visible: Some(false),
            ..Default::default()
        };
        set(ed, id, props);
    }

    /// Circles on a shown layer (x = 0) and two others (x = 6 and 12), each
    /// overlapping the next, with a fill so regions are needed.
    fn three() -> (Editor, [LayerId; 3]) {
        let mut ed = Editor::new(Document::new());
        let shown = Document::default_layer();
        let (a, b) = (layer(&mut ed), layer(&mut ed));
        for (l, x) in [(shown, 0.0), (a, 6.0), (b, 12.0)] {
            circle(&mut ed, l, x);
        }
        let first = crate::regions::regions(ed.document())[0].key.clone();
        ed.apply(&Command::SetRegionFill {
            regions: vec![first],
            fill: Some(RegionFill::colour([200, 0, 0])),
        })
        .unwrap();
        (ed, [shown, a, b])
    }

    /// How many regions each of `layers` has.
    fn pieces(doc: &Document, layers: [LayerId; 3]) -> [usize; 3] {
        let regions = crate::regions::regions(doc);
        layers.map(|l| {
            let on = |r: &&locus_region::Region| crate::regions::layer_of(doc, r) == Some(l);
            regions.iter().filter(on).count()
        })
    }

    #[test]
    fn nothing_hidden_or_nothing_needing_regions_takes_no_copy() {
        let (mut ed, [_, a, _]) = three();
        assert!(for_export(ed.document()).is_none());
        hide(&mut ed, a);
        assert!(for_export(ed.document()).is_some());
        set(
            &mut ed,
            a,
            LayerProps {
                export_enabled: Some(false),
                ..Default::default()
            },
        );
        assert!(for_export(ed.document()).is_none());

        let mut plain = Editor::new(Document::new());
        circle(&mut plain, Document::default_layer(), 0.0);
        hide(&mut plain, Document::default_layer());
        assert!(for_export(plain.document()).is_none());
    }

    /// Hidden beside hidden: they cut each other as when shown and a shown
    /// layer cuts both, but neither cuts anything of it.
    #[test]
    fn hidden_layers_cut_each_other_and_nothing_shown() {
        for interact in [true, false] {
            let (mut ed, ids) = three();
            if interact {
                ed.apply(&Command::SetLayersInteract { on: true }).unwrap();
            } else {
                for id in ids {
                    let cut_by = ids.into_iter().filter(|o| *o != id).collect();
                    let links = RegionLinks {
                        cut_by,
                        knockout_by: Vec::new(),
                    };
                    ed.apply(&Command::SetLayerRegions { id, links }).unwrap();
                }
            }
            hide(&mut ed, ids[1]);
            hide(&mut ed, ids[2]);
            let before = ed.document().clone();
            let copy = for_export(ed.document()).unwrap();
            // The shown disc whole, each hidden one cut as when shown: the
            // middle one by both its neighbours.
            assert_eq!(pieces(&copy, ids), [1, 3, 2], "{interact}");
            assert!(*ed.document() == before);
        }
    }

    #[test]
    fn a_hidden_layer_knocks_out_and_covers_nothing() {
        let (mut ed, [shown, a, _]) = three();
        let links = RegionLinks {
            cut_by: Vec::new(),
            knockout_by: vec![a],
        };
        ed.apply(&Command::SetLayerRegions { id: shown, links })
            .unwrap();
        set(
            &mut ed,
            a,
            LayerProps {
                cover_below: Some(true),
                ..Default::default()
            },
        );
        hide(&mut ed, a);
        let copy = for_export(ed.document()).unwrap();
        assert!(copy.layer(shown).unwrap().regions.knockout_by.is_empty());
        let a = copy.layer(a).unwrap();
        assert!(a.visible && !a.covers_below());
    }
}
