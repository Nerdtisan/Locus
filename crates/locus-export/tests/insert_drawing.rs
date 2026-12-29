// SPDX-License-Identifier: AGPL-3.0-or-later

//! An inserted drawing is the same drawing (#942): one using every entity,
//! constraint and recipe kind, inserted twice, exports each copy as it
//! exports alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::generated::{GenEntity, GeneratedGeometry, PluginRef};
use locus_doc::path_text::TextPath;
use locus_doc::recipe::{Axis, LinearDir, Rotation, Spread};
use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Boolean, Brush, BrushKind, Command, Constraint, Dimension, Document, Editor, EntityId, Geom,
    LayerId, LayerProps, RecipeKind, Style, TextData,
};
use locus_export::{PngOptions, prepare, to_png_model};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};
use locus_stroke::Variation;
use locus_text::{Align, BundledFont, BundledProvider, FontRef};
use std::collections::BTreeSet;

const L: LayerId = Document::default_layer();

struct Draw(Editor);

impl Draw {
    fn run(&mut self, cmd: &Command) -> locus_doc::Applied {
        self.0
            .apply(cmd)
            .unwrap_or_else(|e| panic!("{}: {e}", cmd.label()))
    }
    fn add(&mut self, geom: Geom) -> EntityId {
        self.run(&Command::AddEntity {
            layer: L,
            construction: false,
            style: Style::default(),
            geom,
        })
        .entities[0]
    }
    fn pt(&mut self, x: f64, y: f64) -> EntityId {
        self.add(Geom::Point {
            pos: Vec2::new(x, y),
        })
    }
    fn line(&mut self, x: f64, y: f64, dx: f64, dy: f64) -> (EntityId, EntityId, EntityId) {
        let a = self.pt(x, y);
        let b = self.pt(x + dx, y + dy);
        (self.add(Geom::Line { start: a, end: b }), a, b)
    }
    fn circle(&mut self, x: f64, y: f64, radius: f64) -> (EntityId, EntityId) {
        let center = self.pt(x, y);
        (self.add(Geom::Circle { center, radius }), center)
    }
    fn hold(&mut self, constraint: Constraint) {
        self.run(&Command::AddConstraint { constraint });
    }
    fn recipe(&mut self, kind: RecipeKind, sources: Vec<EntityId>) {
        self.run(&Command::AddRecipe { kind, sources });
    }
}

fn square(side: f64) -> GeneratedGeometry {
    GeneratedGeometry {
        points: vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(side, 0.0),
            Vec2::new(side, side),
            Vec2::new(0.0, side),
        ],
        entities: vec![
            GenEntity::Line(0, 1),
            GenEntity::Line(1, 2),
            GenEntity::Line(2, 3),
            GenEntity::Line(3, 0),
        ],
        constraints: Vec::new(),
    }
}

fn plugin() -> PluginRef {
    PluginRef {
        id: "org.example.square".to_owned(),
        version: "1.0.0".to_owned(),
        params: Vec::new(),
    }
}

/// Every entity, constraint and recipe kind, and what else holds an ID. Each
/// group sits in its own 100 mm row, so no two shapes touch.
fn everything() -> Document {
    use Constraint as C;
    let mut d = Draw(Editor::new(Document::new()));
    for (name, expr) in [("w", "12"), ("h", "w / 2")] {
        d.run(&Command::SetParameter {
            name: name.to_owned(),
            expr: expr.to_owned(),
        });
    }
    let row = |n: u32| f64::from(n) * 100.0;

    let (l1, a1, _) = d.line(0.0, row(0), 20.0, 1.0);
    let (l2, a2, _) = d.line(30.0, row(0), 1.0, 20.0);
    let (l3, _, _) = d.line(60.0, row(0), 20.0, 2.0);
    let (l4, _, _) = d.line(90.0, row(0), 18.0, 1.0);
    d.hold(C::Horizontal { line: l1 });
    d.hold(C::Vertical { line: l2 });
    d.hold(C::Parallel { a: l1, b: l3 });
    d.hold(C::Perpendicular { a: l2, b: l4 });
    d.hold(C::Fix { point: a1 });
    let free = d.pt(5.0, row(0) + 8.0);
    d.hold(C::Coincident { a: free, b: a2 });
    let on = d.pt(10.0, row(0) + 3.0);
    d.hold(C::PointOnCurve {
        point: on,
        curve: l1,
    });
    let mid = d.pt(70.0, row(0) + 5.0);
    d.hold(C::Midpoint {
        point: mid,
        line: l3,
    });
    let (l5, _, _) = d.line(120.0, row(0), 10.0, 0.5);
    let (l6, _, _) = d.line(140.0, row(0), 10.0, 1.0);
    d.hold(C::Collinear { a: l5, b: l6 });

    let (c1, _) = d.circle(0.0, row(1), 5.0);
    let (c2, _) = d.circle(1.0, row(1) + 1.0, 8.0);
    let (c3, _) = d.circle(40.0, row(1), 4.0);
    let (tangent, _, _) = d.line(30.0, row(1) + 4.5, 20.0, 0.2);
    d.hold(C::Concentric { a: c1, b: c2 });
    d.hold(C::Equal { a: c1, b: c3 });
    d.hold(C::Tangent { a: c3, b: tangent });
    d.hold(C::Radius {
        curve: c1,
        dim: Dimension::driving(6.0),
    });
    d.hold(C::Diameter {
        curve: c2,
        dim: Dimension::driving(18.0),
    });
    let left = d.pt(80.0, row(1));
    let right = d.pt(101.0, row(1) + 1.0);
    let (axis, _, _) = d.line(90.0, row(1) - 10.0, 0.0, 20.0);
    d.hold(C::Symmetric {
        a: left,
        b: right,
        axis,
    });

    let (l7, a7, b7) = d.line(0.0, row(2), 10.0, 1.0);
    let (l8, _, _) = d.line(0.0, row(2) + 20.0, 4.0, 8.0);
    d.run(&Command::AddDimensionExpr {
        constraint: C::Distance {
            a: a7,
            b: b7,
            dim: Dimension::driving(12.0),
        },
        expr: "w".to_owned(),
    });
    d.hold(C::Angle {
        a: l7,
        b: l8,
        dim: Dimension::driving(1.0),
    });
    let p = d.pt(40.0, row(2));
    let q = d.pt(52.0, row(2) + 7.0);
    d.hold(C::HorizontalDistance {
        a: p,
        b: q,
        dim: Dimension::driving(15.0),
    });
    d.run(&Command::AddDimensionExpr {
        constraint: C::VerticalDistance {
            a: p,
            b: q,
            dim: Dimension::driving(6.0),
        },
        expr: "h".to_owned(),
    });
    let scaled = d.pt(70.0, row(2));
    d.hold(C::ScaledOffset {
        point: scaled,
        from: p,
        a: a7,
        b: b7,
        factor: 2.0,
    });
    let centre = d.pt(100.0, row(2));
    let start = d.pt(110.0, row(2));
    let end = d.pt(100.0, row(2) + 10.0);
    d.add(Geom::Arc {
        center: centre,
        start,
        end,
    });
    let [s, sc, ec, e] = [(0.0, 0.0), (5.0, 9.0), (15.0, 9.0), (20.0, 0.0)]
        .map(|(x, y)| d.pt(120.0 + x, row(2) + y));
    let bezier = d.add(Geom::Bezier {
        start: s,
        start_ctrl: sc,
        end_ctrl: ec,
        end: e,
    });

    let anchor = d.pt(0.0, row(3));
    let dir = d.pt(10.0, row(3));
    let text = TextData::new(
        "Ab",
        FontRef::bundled(BundledFont::Figtree),
        12.0,
        Align::Left,
        1.0,
        &BundledProvider,
    )
    .unwrap();
    d.add(Geom::Text {
        anchor,
        dir,
        text: Box::new(text.clone()),
    });
    let (path, _, _) = d.line(40.0, row(3), 60.0, 10.0);
    let anchor = d.pt(40.0, row(3) - 20.0);
    let dir = d.pt(50.0, row(3) - 20.0);
    let mut on_path = text;
    on_path.path = Some(Box::new(TextPath::new(vec![path])));
    d.add(Geom::Text {
        anchor,
        dir,
        text: Box::new(on_path),
    });

    // A mirror, an offset, a grid along a line, a circle, a path pattern and
    // both kinds of plugin object.
    let (axis, _, _) = d.line(20.0, row(4) - 20.0, 0.0, 40.0);
    let (source, _) = d.circle(0.0, row(4), 3.0);
    d.recipe(RecipeKind::Mirror { axis }, vec![source]);
    let (source, _) = d.circle(60.0, row(4), 6.0);
    d.recipe(
        RecipeKind::Offset {
            distance: 2.0,
            sharp: false,
            expr: Some("h / 3".to_owned()),
            of: None,
        },
        vec![source],
    );
    let (guide, _, _) = d.line(100.0, row(4) - 30.0, 10.0, 0.0);
    let (source, _) = d.circle(100.0, row(4), 2.0);
    let dir = |axis, spacing: &str| LinearDir {
        axis,
        count: "3".to_owned(),
        spacing: spacing.to_owned(),
        symmetric: false,
    };
    d.recipe(
        RecipeKind::Linear {
            dir1: dir(Axis::Line(guide), "w"),
            dir2: Some(dir(Axis::Y, "h")),
        },
        vec![source],
    );
    let (source, _) = d.circle(180.0, row(4), 2.0);
    let centre = d.pt(200.0, row(4));
    d.recipe(
        RecipeKind::Circular {
            centre,
            count: "4".to_owned(),
            angle: "360".to_owned(),
            symmetric: false,
            rotate: true,
        },
        vec![source],
    );
    let (run, _, _) = d.line(0.0, row(5), 80.0, 0.0);
    let (source, _) = d.circle(0.0, row(5) + 20.0, 2.0);
    d.recipe(
        RecipeKind::AlongPath {
            curves: vec![run],
            spread: Spread::Count("4".to_owned()),
            start: "0".to_owned(),
            end: "0".to_owned(),
            offset: "h".to_owned(),
            rotation: Rotation::Along,
            flip: false,
            reverse: false,
        },
        vec![source],
    );
    d.run(&Command::AddGenerated {
        layer: L,
        origin: Vec2::new(0.0, row(6)),
        plugin: plugin(),
        output: square(10.0),
    });
    let (chain, _, _) = d.line(40.0, row(6), 30.0, 0.0);
    d.recipe(
        RecipeKind::Modified {
            plugin: plugin(),
            input_hash: 0,
            output: square(8.0),
        },
        vec![chain],
    );

    // Two circles joined, a filled circle, and a brush on the curve.
    let (first, _) = d.circle(0.0, row(7), 10.0);
    let (second, _) = d.circle(12.0, row(7), 10.0);
    let key = |id: EntityId| RegionKey {
        bounds: vec![id.get()],
        index: 0,
    };
    d.run(&Command::AddBoolean {
        boolean: Boolean {
            op: BoolOp::Union,
            targets: vec![key(first), key(second)],
            tools: Vec::new(),
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        },
    });
    let (filled, _) = d.circle(50.0, row(7), 10.0);
    d.run(&Command::SetRegionFill {
        regions: vec![key(filled)],
        fill: Some(RegionFill::colour([200, 30, 30])),
    });
    d.run(&Command::AddBrush {
        brush: Brush {
            name: "Nib".to_owned(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle: 0.5,
                roundness: 0.2,
                size: 2.0,
                variation: Variation::Fixed,
            },
        },
        apply: vec![bezier],
    });
    d.0.into_document()
}

/// Every exported stroke of the layer called `name`, as text without IDs. A
/// closed one may start at any of its segments, so it is read from the
/// first of them in this order.
fn paths(doc: &Document, name: &str) -> Vec<String> {
    let model = prepare(doc, false).model;
    let mut out: Vec<String> = model
        .layers
        .iter()
        .filter(|l| l.name == name)
        .flat_map(|l| &l.paths)
        .map(|p| {
            let mut shapes: Vec<String> = p.segs.iter().map(|s| format!("{:?}", s.shape)).collect();
            if p.closed {
                let first = (0..shapes.len()).min_by_key(|i| &shapes[*i]).unwrap_or(0);
                shapes.rotate_left(first);
            }
            format!("{} {shapes:?}", p.closed)
        })
        .collect();
    out.sort();
    out
}

/// The saved drawing without its ID counter, which Undo never turns back:
/// an ID is not used twice.
fn contents(doc: &Document) -> String {
    let text = locus_doc::file::save(doc).unwrap();
    text.lines()
        .filter(|l| !l.trim_start().starts_with("next_id:"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_drawing_with_every_kind_inserted_twice_exports_as_alone() {
    let source = everything();
    // The drawing above really holds every kind.
    let entities: BTreeSet<String> = source
        .entities()
        .iter()
        .map(|(_, e)| format!("{:?}", e.geom.kind()))
        .collect();
    assert_eq!(entities.len(), 6, "{entities:?}");
    let constraints: BTreeSet<&str> = source.constraints().values().map(|c| c.name()).collect();
    assert_eq!(constraints.len(), 20, "{constraints:?}");
    let recipes: BTreeSet<&str> = source.recipes().values().map(|r| r.kind.name()).collect();
    assert_eq!(recipes.len(), 7, "{recipes:?}");

    let alone = paths(&source, "Layer 1");
    assert!(!alone.is_empty());
    let text = locus_doc::file::save(&source).unwrap();
    let mut ed = Editor::new(Document::new());
    let before = contents(ed.document());
    let insert = Command::InsertDrawing {
        text,
        offset: Default::default(),
    };
    ed.apply(&insert).unwrap();
    assert_eq!(paths(ed.document(), "Layer 1 2"), alone);
    let once = contents(ed.document());
    ed.apply(&insert).unwrap();
    assert_eq!(paths(ed.document(), "Layer 1 2"), alone);
    assert_eq!(paths(ed.document(), "Layer 1 3"), alone);

    // The result is a drawing that Open takes, and each insert is one step.
    let twice = locus_doc::file::save(ed.document()).unwrap();
    let opened = locus_doc::file::load(&twice).unwrap();
    assert_eq!(locus_doc::file::save(&opened).unwrap(), twice);
    ed.undo().unwrap();
    assert_eq!(contents(ed.document()), once);
    ed.undo().unwrap();
    assert_eq!(contents(ed.document()), before);
    ed.redo().unwrap();
    assert_eq!(contents(ed.document()), once);
}

#[test]
fn an_inserted_covering_layer_hides_the_lines_it_is_over() {
    // The open drawing: one line across the middle.
    let mut open = Draw(Editor::new(Document::new()));
    open.line(-10.0, 5.0, 30.0, 0.0);
    // The other: a filled square on a layer that covers the layers below.
    let mut other = Draw(Editor::new(Document::new()));
    let p = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)].map(|(x, y)| other.pt(x, y));
    for i in 0..4 {
        other.add(Geom::Line {
            start: p[i],
            end: p[(i + 1) % 4],
        });
    }
    let regions = locus_doc::regions::regions(other.0.document())
        .into_iter()
        .map(|r| r.key)
        .collect();
    other.run(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill::colour([0, 255, 255])),
    });
    other.run(&Command::SetLayerProps {
        id: L,
        props: LayerProps {
            cover_below: Some(true),
            ..LayerProps::default()
        },
    });

    // A point of the line inside the square, painted as the page is.
    let under = |doc: &Document| {
        let model = prepare(doc, false).model;
        let png = to_png_model(&model, &PngOptions::default()).unwrap();
        let image = tiny_skia::Pixmap::decode_png(&png).unwrap();
        let (_, page) = model.page().unwrap();
        let scale = f64::from(image.width()) / (page.width() + 2.0);
        let x = (5.0 - page.min.x + 1.0) * scale;
        let y = (page.max.y - 5.0 + 1.0) * scale;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let p = image.pixel(x as u32, y as u32).unwrap().demultiply();
        [p.red(), p.green(), p.blue()]
    };
    assert_eq!(under(open.0.document()), [0, 0, 0], "the line shows");
    open.run(&Command::InsertDrawing {
        text: locus_doc::file::save(other.0.document()).unwrap(),
        offset: Default::default(),
    });
    assert_eq!(under(open.0.document()), [0, 255, 255], "covered");
}
