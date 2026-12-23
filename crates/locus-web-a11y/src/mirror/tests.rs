// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use egui::accesskit::{Action, Node, Role, TreeId, TreeInfo};

fn run(ctx: &egui::Context, add: impl FnMut(&mut egui::Ui)) -> TreeUpdate {
    let mut out = ctx.run_ui(egui::RawInput::default(), add);
    // Nothing is painted here, so the font atlas goes nowhere.
    out.textures_delta.clear();
    let Some(update) = out.platform_output.accesskit_update else {
        panic!("egui sent no tree")
    };
    update
}

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

/// The id of the element with this attribute value.
fn find(edits: &[Edit], attribute: &str, wanted: &str) -> Option<u64> {
    edits.iter().find_map(|e| match e {
        Edit::Attribute {
            id,
            name,
            value: Some(v),
        } if *name == attribute && v == wanted => Some(*id),
        _ => None,
    })
}

fn attribute<'a>(edits: &'a [Edit], id: u64, attribute: &str) -> Option<&'a str> {
    edits.iter().find_map(|e| match e {
        Edit::Attribute { id: i, name, value } if *i == id && *name == attribute => {
            value.as_deref()
        }
        _ => None,
    })
}

#[test]
// Plain egui widgets: this crate has no theme of its own.
#[allow(clippy::disallowed_methods)]
fn egui_widgets_get_names_roles_and_states() {
    let ctx = context();
    let mut on = true;
    let mut mirror = Mirror::default();
    let update = run(&ctx, |ui| {
        let _ = ui.button("Cut");
        ui.add(egui::Checkbox::new(&mut on, "Snap"));
        let _ = ui.selectable_label(true, "Line");
        ui.label("Ready");
        ui.add_enabled(false, egui::Button::new("Weld"));
    });
    let edits = mirror.update(&update);
    for (name, role) in [("Cut", "button"), ("Snap", "checkbox"), ("Weld", "button")] {
        let Some(id) = find(&edits, "aria-label", name) else {
            panic!("no {name}: {edits:?}")
        };
        assert_eq!(attribute(&edits, id, "role"), Some(role));
    }
    let Some(snap) = find(&edits, "aria-label", "Snap") else {
        panic!("no Snap")
    };
    assert_eq!(attribute(&edits, snap, "aria-checked"), Some("true"));
    let Some(weld) = find(&edits, "aria-label", "Weld") else {
        panic!("no Weld")
    };
    assert_eq!(attribute(&edits, weld, "aria-disabled"), Some("true"));
    assert!(
        edits
            .iter()
            .any(|e| matches!(e, Edit::Text { text, .. } if text == "Ready")),
        "{edits:?}"
    );
}

#[test]
fn the_same_tree_again_changes_nothing() {
    let ctx = context();
    let mut mirror = Mirror::default();
    let draw = |ui: &mut egui::Ui| {
        let _ = ui.button("Cut");
        ui.label("Ready");
    };
    let first = run(&ctx, draw);
    assert!(!mirror.update(&first).is_empty());
    let again = run(&ctx, draw);
    assert_eq!(mirror.update(&again), Vec::new());
}

fn tree(nodes: Vec<(u64, Node)>, focus: u64) -> TreeUpdate {
    TreeUpdate {
        nodes: nodes.into_iter().map(|(i, n)| (NodeId(i), n)).collect(),
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(focus),
    }
}

fn node(role: Role, label: &str, children: &[u64]) -> Node {
    let mut n = Node::new(role);
    if !label.is_empty() {
        n.set_label(label);
    }
    n.set_children(children.iter().map(|c| NodeId(*c)).collect::<Vec<_>>());
    n
}

fn window(rest: Vec<(u64, Node)>, focus: u64) -> TreeUpdate {
    let ids: Vec<u64> = rest.iter().map(|(i, _)| *i).collect();
    let mut nodes = vec![(1, node(Role::GenericContainer, "", &ids))];
    nodes.extend(rest);
    tree(nodes, focus)
}

#[test]
fn a_rename_edits_in_place_and_a_new_role_replaces() {
    let mut mirror = Mirror::default();
    mirror.update(&window(vec![(2, node(Role::Button, "Cut", &[]))], 1));
    let renamed = mirror.update(&window(vec![(2, node(Role::Button, "Score", &[]))], 1));
    assert_eq!(
        renamed,
        vec![Edit::Attribute {
            id: 2,
            name: "aria-label",
            value: Some("Score".into())
        }]
    );
    let other = mirror.update(&window(vec![(2, node(Role::CheckBox, "Score", &[]))], 1));
    assert_eq!(other.first(), Some(&Edit::Replace(2)), "{other:?}");
    assert!(other.contains(&Edit::Children {
        parent: Some(1),
        children: vec![2]
    }));
}

#[test]
fn what_goes_is_removed_and_focus_is_followed() {
    let mut mirror = Mirror::default();
    let two = vec![
        (2, node(Role::Button, "Cut", &[])),
        (3, node(Role::Button, "Weld", &[])),
    ];
    let first = mirror.update(&window(two.clone(), 3));
    assert!(first.contains(&Edit::Focus(Some(3))));
    assert!(mirror.contains(3));
    let after = mirror.update(&window(two[..1].to_vec(), 3));
    assert!(after.contains(&Edit::Remove(3)), "{after:?}");
    assert!(after.contains(&Edit::Focus(None)));
    assert!(!mirror.contains(3));
}

/// A list that keeps the focus and says which row it is on (the Objects
/// list): the page is told the row, or its reader never hears the arrows.
#[test]
fn an_active_descendant_is_where_the_focus_is() {
    let list = |active: Option<u64>| {
        let mut list = node(Role::ListBox, "Objects list", &[3, 4]);
        if let Some(row) = active {
            list.set_active_descendant(NodeId(row));
        }
        tree(
            vec![
                (1, node(Role::GenericContainer, "", &[2])),
                (2, list),
                (3, node(Role::ListBoxOption, "Line", &[])),
                (4, node(Role::ListBoxOption, "Circle", &[])),
            ],
            2,
        )
    };
    let mut mirror = Mirror::default();
    assert!(
        mirror
            .update(&list(Some(3)))
            .contains(&Edit::Focus(Some(3)))
    );
    assert_eq!(mirror.update(&list(Some(4))), vec![Edit::Focus(Some(4))]);
    // Scrolled away, or a row that is not in the tree: the list itself.
    assert_eq!(mirror.update(&list(None)), vec![Edit::Focus(Some(2))]);
    assert_eq!(mirror.update(&list(Some(9))), Vec::new());
}

/// The export's waiting line: text that can hold the focus.
#[test]
fn a_note_has_its_name() {
    let mut mirror = Mirror::default();
    let edits = mirror.update(&window(vec![(2, node(Role::Note, "Preparing", &[]))], 2));
    assert_eq!(attribute(&edits, 2, "role"), Some("note"), "{edits:?}");
    assert_eq!(attribute(&edits, 2, "aria-label"), Some("Preparing"));
}

#[test]
fn a_live_region_speaks_when_it_changes_and_not_at_the_start() {
    let said = |text: &str, live| {
        let mut n = Node::new(Role::Label);
        n.set_value(text);
        n.set_live(live);
        window(vec![(2, n)], 1)
    };
    let announcements = |edits: Vec<Edit>| {
        edits
            .into_iter()
            .filter(|e| matches!(e, Edit::Announce { .. }))
            .collect::<Vec<_>>()
    };
    let mut mirror = Mirror::default();
    assert_eq!(
        announcements(mirror.update(&said("Old news", Live::Polite))),
        []
    );
    assert_eq!(
        announcements(mirror.update(&said("Saved", Live::Polite))),
        [Edit::Announce {
            urgent: false,
            text: "Saved".into()
        }]
    );
    assert_eq!(
        announcements(mirror.update(&said("Saved", Live::Polite))),
        []
    );
    // egui says a repeated message with a space on the end.
    assert_eq!(
        announcements(mirror.update(&said("Saved ", Live::Assertive))),
        [Edit::Announce {
            urgent: true,
            text: "Saved ".into()
        }]
    );
}

#[test]
fn a_very_large_tree_is_bounded_and_keeps_the_focused_item() {
    let many: Vec<(u64, Node)> = (2..10_002)
        .map(|i| (i, node(Role::Button, "Row", &[])))
        .collect();
    let mut mirror = Mirror::default();
    let edits = mirror.update(&window(many, 10_001));
    let made = edits
        .iter()
        .filter(|e| matches!(e, Edit::Create(_)))
        .count();
    assert_eq!(made, MAX_NODES + 1, "the items and the line saying more");
    assert!(mirror.contains(10_001), "the focused row is in");
    assert!(!mirror.contains(MORE));
    let left = 10_001 - MAX_NODES;
    assert!(
        edits
            .iter()
            .any(|e| matches!(e, Edit::Text { id: MORE, text }
            if text == &format!("{left} more items are not listed")))
    );
}

#[test]
fn a_loop_or_a_missing_child_does_not_hang() {
    let mut mirror = Mirror::default();
    let update = tree(
        vec![
            (1, node(Role::GenericContainer, "", &[2, 9])),
            (2, node(Role::Group, "A", &[1, 2])),
        ],
        2,
    );
    assert!(!mirror.update(&update).is_empty());
}

#[test]
fn the_whole_app_is_not_called_a_dialog() {
    let ctx = context();
    let mut mirror = Mirror::default();
    let update = run(&ctx, |ui| {
        let _ = ui.button("Cut");
    });
    let Some(root) = update.tree.as_ref().map(|t| t.root.0) else {
        panic!("no root")
    };
    let edits = mirror.update(&update);
    assert_eq!(attribute(&edits, root, "role"), None, "{edits:?}");
}

#[test]
fn a_full_tree_is_compared_quickly() {
    let many: Vec<(u64, Node)> = (2..MAX_NODES as u64)
        .map(|i| (i, node(Role::Button, "Row", &[])))
        .collect();
    let update = window(many, 1);
    let mut mirror = Mirror::default();
    mirror.update(&update);
    let start = std::time::Instant::now();
    for _ in 0..10 {
        assert!(mirror.update(&update).is_empty());
    }
    // Printed for the record; the limit only catches something quadratic.
    let each = start.elapsed() / 10;
    println!("{MAX_NODES} unchanged nodes: {each:?} a pass");
    assert!(each < std::time::Duration::from_millis(250), "{each:?}");
}

#[test]
fn nothing_writes_html() {
    let dom = include_str!("../dom.rs");
    for call in [
        "inner_html",
        "outer_html",
        "insert_adjacent",
        "create_contextual_fragment",
        "eval(",
        "document.write",
    ] {
        assert!(!dom.contains(call), "{call} in dom.rs");
    }
}

/// A `menu` or `menubar` may not hold plain buttons, as egui's do.
#[test]
fn menus_are_groups_until_their_items_are_menu_items() {
    for menu in [Role::Menu, Role::MenuBar] {
        assert_eq!(role(&Node::new(menu)), Some("group"));
    }
}

/// AccessKit counts a row's place from 0 and ARIA from 1: passed through,
/// the first of two reads as "0 of 2".
#[test]
fn a_rows_place_in_the_list_counts_from_one() {
    let mut row = node(Role::ListBoxOption, "Line", &[]);
    row.set_position_in_set(0);
    row.set_size_of_set(2);
    let edits = Mirror::default().update(&window(vec![(2, row)], 2));
    assert_eq!(attribute(&edits, 2, "aria-posinset"), Some("1"));
    assert_eq!(attribute(&edits, 2, "aria-setsize"), Some("2"));
}

/// A reader's focus is passed on only where egui would move the keyboard:
/// reading a label must not count as the person moving. What a node takes is
/// read again on every pass, so a button that is disabled or enabled follows.
#[test]
fn focus_is_asked_only_of_what_takes_it() {
    let button = |focus: bool, disabled: bool| {
        let mut b = node(Role::Button, "Export", &[]);
        b.add_action(Action::Click);
        if focus {
            b.add_action(Action::Focus);
        }
        if disabled {
            b.set_disabled();
        }
        b
    };
    let mut mirror = Mirror::default();
    for (focus, disabled) in [
        (true, true),
        (true, false),
        (true, true),
        (false, false),
        (true, false),
    ] {
        let words = node(Role::Label, "Machine", &[]);
        mirror.update(&window(vec![(2, button(focus, disabled)), (3, words)], 1));
        let now = format!("focus {focus}, disabled {disabled}");
        assert_eq!(mirror.asks(2, Action::Focus), focus && !disabled, "{now}");
        assert!(!mirror.asks(3, Action::Focus), "plain words");
        // Only Focus is held back.
        for id in [2, 3] {
            assert!(mirror.asks(id, Action::Click), "{now}");
        }
    }
    mirror.update(&window(Vec::new(), 1));
    assert!(!mirror.asks(2, Action::Focus), "gone");
}
