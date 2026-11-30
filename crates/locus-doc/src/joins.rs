// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which points are one place: shared identity (SPEC §4), or held together
//! by Coincident constraints. Used wherever curves are followed end to end
//! (chain select #220, text on a path #392).

use crate::constraint::Constraint;
use crate::document::Document;
use crate::entity::Geom;
use crate::ids::EntityId;
use std::collections::BTreeMap;

/// Union-find over point ids, joined by Coincident constraints.
#[derive(Debug, Clone, Default)]
pub struct Joins(BTreeMap<EntityId, EntityId>);

impl Joins {
    #[must_use]
    pub fn new(doc: &Document) -> Self {
        let mut j = Self(BTreeMap::new());
        let is_point = |id: &EntityId| {
            doc.entity(*id)
                .is_some_and(|e| matches!(e.geom, Geom::Point { .. }))
        };
        for c in doc.constraints().values() {
            if let Constraint::Coincident { a, b } = c
                && is_point(a)
                && is_point(b)
            {
                let (ra, rb) = (j.root(*a), j.root(*b));
                if ra != rb {
                    j.0.insert(ra, rb);
                }
            }
        }
        j
    }

    /// The one point that stands for every point joined to `id`.
    #[must_use]
    pub fn root(&self, mut id: EntityId) -> EntityId {
        // Bounded by the number of joins, so a hostile file can't loop.
        for _ in 0..=self.0.len() {
            match self.0.get(&id) {
                Some(next) if *next != id => id = *next,
                _ => break,
            }
        }
        id
    }
}
