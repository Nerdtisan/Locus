// SPDX-License-Identifier: AGPL-3.0-or-later

//! The copy, as data: what each element should be, and the edits that take
//! the page from one pass's tree to the next. Unchanged elements get no edit,
//! so a screen reader's place in the page is not thrown away every frame.

use egui::accesskit::{Action, Live, Node, NodeId, Role, Toggled, TreeUpdate};
use std::collections::{HashMap, HashSet};

/// The most elements the copy holds. egui sends what it drew, so an ordinary
/// window is a few hundred; this stops a pathological one freezing the page.
pub const MAX_NODES: usize = 3_000;

/// The line that stands for what [`MAX_NODES`] left out. Not an egui id.
pub const MORE: u64 = u64::MAX;

/// The attributes the copy sets. Every value is written as an attribute
/// value or as text, never as HTML: names come from drawings.
pub const ATTRIBUTES: [&str; 13] = [
    "role",
    "aria-label",
    "aria-checked",
    "aria-pressed",
    "aria-selected",
    "aria-expanded",
    "aria-disabled",
    "aria-modal",
    "aria-posinset",
    "aria-setsize",
    "aria-valuenow",
    "aria-valuemin",
    "aria-valuemax",
];

type Attrs = [Option<String>; ATTRIBUTES.len()];

/// One change to the page. Apply them in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// A new element.
    Create(u64),
    /// The role changed: a new element takes the old one's place.
    Replace(u64),
    Attribute {
        id: u64,
        name: &'static str,
        value: Option<String>,
    },
    /// The text of an element with no children.
    Text {
        id: u64,
        text: String,
    },
    /// The children of `parent` (`None`: the copy's own container), in order.
    Children {
        parent: Option<u64>,
        children: Vec<u64>,
    },
    Remove(u64),
    /// Where egui's keyboard focus is now.
    Focus(Option<u64>),
    /// Something to be spoken.
    Announce {
        urgent: bool,
        text: String,
    },
}

#[derive(Debug, Default, PartialEq)]
struct Element {
    attrs: Attrs,
    text: String,
    children: Vec<u64>,
    /// What a live region last said.
    live: String,
    /// egui would move the keyboard here if asked. It offers the action on a
    /// disabled widget too, and then does not.
    takes_focus: bool,
}

/// What the page holds now.
#[derive(Debug, Default)]
pub struct Mirror {
    shadow: HashMap<u64, Element>,
    root: Option<u64>,
    focus: Option<u64>,
    started: bool,
}

/// The ARIA role for an egui node, or `None` for plain text or a plain box.
fn role(node: &Node) -> Option<&'static str> {
    Some(match node.role() {
        Role::Button | Role::DisclosureTriangle | Role::ColorWell | Role::DefaultButton => "button",
        Role::CheckBox => "checkbox",
        Role::Switch => "switch",
        Role::RadioButton => "radio",
        Role::RadioGroup => "radiogroup",
        Role::TextInput
        | Role::MultilineTextInput
        | Role::SearchInput
        | Role::PasswordInput
        | Role::NumberInput => "textbox",
        Role::Slider => "slider",
        Role::SpinButton => "spinbutton",
        Role::ComboBox | Role::EditableComboBox => "combobox",
        Role::ListBox => "listbox",
        Role::ListBoxOption | Role::MenuListOption => "option",
        Role::MenuItem => "menuitem",
        Role::Tab => "tab",
        Role::TabList => "tablist",
        Role::Window | Role::Dialog => "dialog",
        Role::AlertDialog => "alertdialog",
        Role::Link => "link",
        Role::Heading => "heading",
        Role::List => "list",
        Role::ListItem => "listitem",
        Role::Tree => "tree",
        Role::TreeItem => "treeitem",
        // egui's menu bar and drop-downs hold plain buttons, which a `menu`
        // or `menubar` may not: a group until they are real menus (stage 2).
        Role::Group | Role::Pane | Role::Menu | Role::MenuBar => "group",
        Role::Splitter => "separator",
        Role::ProgressIndicator => "progressbar",
        Role::Image => "img",
        // Text that can hold the focus and is not to be pressed.
        Role::Note => "note",
        _ => return None,
    })
}

/// The words a node has of its own. A text label keeps them in its value.
fn words(node: &Node) -> &str {
    node.label()
        .or_else(|| match node.role() {
            // A field's value is its contents, not its name (stage 2).
            Role::Label | Role::Status | Role::Alert | Role::Unknown | Role::GenericContainer => {
                node.value()
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn element(node: &Node, children: Vec<u64>) -> Element {
    let role = role(node);
    let name = words(node);
    let mut attrs = Attrs::default();
    let mut set = |key: &str, value: Option<String>| {
        if let Some(i) = ATTRIBUTES.iter().position(|a| *a == key) {
            attrs[i] = value;
        }
    };
    set("role", role.map(str::to_owned));
    let named = role.is_some() && !name.is_empty();
    set("aria-label", named.then(|| name.to_owned()));
    if let Some(toggled) = node.toggled() {
        let state = match toggled {
            Toggled::True => "true",
            Toggled::False => "false",
            Toggled::Mixed => "mixed",
        }
        .to_owned();
        match role {
            Some("button") => set("aria-pressed", Some(state)),
            Some("tab" | "option" | "treeitem") => set("aria-selected", Some(state)),
            Some("checkbox" | "switch" | "radio" | "menuitem") => set("aria-checked", Some(state)),
            _ => {}
        }
    }
    if let Some(selected) = node.is_selected() {
        set("aria-selected", Some(selected.to_string()));
    }
    set("aria-expanded", node.is_expanded().map(|e| e.to_string()));
    set(
        "aria-disabled",
        node.is_disabled().then(|| "true".to_owned()),
    );
    set("aria-modal", node.is_modal().then(|| "true".to_owned()));
    set(
        "aria-posinset",
        // AccessKit counts from 0, ARIA from 1.
        node.position_in_set().map(|n| (n + 1).to_string()),
    );
    set("aria-setsize", node.size_of_set().map(|n| n.to_string()));
    if matches!(role, Some("slider" | "spinbutton" | "progressbar")) {
        set("aria-valuenow", node.numeric_value().map(|n| n.to_string()));
        set(
            "aria-valuemin",
            node.min_numeric_value().map(|n| n.to_string()),
        );
        set(
            "aria-valuemax",
            node.max_numeric_value().map(|n| n.to_string()),
        );
    }
    let text = if role.is_none() && children.is_empty() {
        name.to_owned()
    } else {
        String::new()
    };
    Element {
        attrs,
        text,
        children,
        live: String::new(),
        takes_focus: node.supports_action(Action::Focus) && !node.is_disabled(),
    }
}

/// The ids to copy, depth first from the root, at most [`MAX_NODES`], with the
/// way to the focused node first so it is never the part left out.
fn chosen(nodes: &HashMap<u64, &Node>, root: u64, focus: u64) -> (HashSet<u64>, usize) {
    let mut parent = HashMap::with_capacity(nodes.len());
    let mut all = Vec::with_capacity(nodes.len());
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(node) = nodes.get(&id) else { continue };
        // Text runs are egui's per-line pieces of a label or a field, under it.
        // The label has the words itself; a field's contents are stage 2.
        if node.is_hidden() || node.role() == Role::TextRun {
            continue;
        }
        all.push(id);
        for child in node.children().iter().rev() {
            // A node reached twice would make a loop in the page.
            if child.0 != root && !parent.contains_key(&child.0) {
                parent.insert(child.0, id);
                stack.push(child.0);
            }
        }
    }
    if all.len() <= MAX_NODES {
        return (all.into_iter().collect(), 0);
    }
    let mut keep = HashSet::with_capacity(MAX_NODES);
    let mut up = (parent.contains_key(&focus) || focus == root).then_some(focus);
    while let Some(id) = up {
        keep.insert(id);
        up = parent.get(&id).copied();
    }
    for &id in &all {
        if keep.len() >= MAX_NODES {
            break;
        }
        // Depth first, so a parent is always taken before its children.
        keep.insert(id);
    }
    let left_out = all.len() - keep.len();
    (keep, left_out)
}

/// The text of a node and everything under it.
fn all_words(nodes: &HashMap<u64, &Node>, id: u64, depth: u8, out: &mut Vec<String>) {
    let Some(node) = nodes.get(&id) else { return };
    let own = node.value().or_else(|| node.label()).unwrap_or_default();
    if !own.is_empty() {
        out.push(own.to_owned());
    } else if depth < 8 {
        for child in node.children() {
            all_words(nodes, child.0, depth + 1, out);
        }
    }
}

impl Mirror {
    /// Is `id` an element of the copy? Requests for anything else are dropped.
    #[must_use]
    pub fn contains(&self, id: u64) -> bool {
        id != MORE && self.shadow.contains_key(&id)
    }

    /// Is this request from the page one to pass on to egui?
    #[must_use]
    pub fn asks(&self, id: u64, action: Action) -> bool {
        // Any request counts as the person moving, so a Focus goes only where
        // the keyboard would: reading a label changes nothing. Nor does Focus
        // on what the page was just told has it, a reader following the app.
        action != Action::Focus
            || (self.focus != Some(id) && self.shadow.get(&id).is_some_and(|e| e.takes_focus))
    }

    /// The edits that make the page match `update`, egui's whole tree.
    pub fn update(&mut self, update: &TreeUpdate) -> Vec<Edit> {
        let nodes: HashMap<u64, &Node> = update.nodes.iter().map(|(i, n)| (i.0, n)).collect();
        if let Some(tree) = &update.tree {
            self.root = Some(tree.root.0);
        }
        let Some(root) = self.root else {
            return Vec::new();
        };
        // A list that keeps the focus says which of its rows it is on.
        let at = nodes
            .get(&update.focus.0)
            .and_then(|n| n.active_descendant())
            .map(|d| d.0)
            .filter(|d| nodes.contains_key(d))
            .unwrap_or(update.focus.0);
        let (keep, left_out) = chosen(&nodes, root, at);

        let mut next: Vec<(u64, Element)> = Vec::with_capacity(keep.len() + 1);
        let mut polite = Vec::new();
        let mut urgent = Vec::new();
        // In egui's own order, which is the order things were drawn.
        for (NodeId(id), node) in &update.nodes {
            if !keep.contains(id) {
                continue;
            }
            let mut children: Vec<u64> = node
                .children()
                .iter()
                .map(|c| c.0)
                .filter(|c| keep.contains(c))
                .collect();
            if *id == root && left_out > 0 {
                children.push(MORE);
            }
            let mut element = element(node, children);
            // egui calls its whole surface a window. It is the app, which the
            // canvas already says; "dialog" round everything would be wrong.
            if *id == root {
                element.attrs = Attrs::default();
            }
            if let Some(live @ (Live::Polite | Live::Assertive)) = node.live() {
                let mut said = Vec::new();
                all_words(&nodes, *id, 0, &mut said);
                element.live = said.join(" ");
                let before = self.shadow.get(id).map(|e| e.live.as_str());
                // What is on screen when the copy starts is not news.
                if self.started && !element.live.is_empty() && before != Some(&element.live) {
                    match live {
                        Live::Assertive => urgent.push(element.live.clone()),
                        _ => polite.push(element.live.clone()),
                    }
                }
            }
            next.push((*id, element));
        }
        if left_out > 0 {
            next.push((
                MORE,
                Element {
                    text: format!("{left_out} more items are not listed"),
                    ..Element::default()
                },
            ));
        }

        let mut edits = Vec::new();
        let mut fresh = HashSet::new();
        for (id, new) in &next {
            let old = self.shadow.get(id);
            // Attribute 0 is the role. egui's automatic ids can pass to another
            // widget when the layout changes; that must not look like a rename.
            let replace = old.is_some_and(|o| o.attrs[0] != new.attrs[0]);
            if old.is_none() {
                edits.push(Edit::Create(*id));
                fresh.insert(*id);
            } else if replace {
                edits.push(Edit::Replace(*id));
                fresh.insert(*id);
            }
            let old = old.filter(|_| !replace);
            for (i, name) in ATTRIBUTES.iter().enumerate() {
                if old.and_then(|o| o.attrs[i].as_ref()) != new.attrs[i].as_ref() {
                    edits.push(Edit::Attribute {
                        id: *id,
                        name,
                        value: new.attrs[i].clone(),
                    });
                }
            }
            if old.map_or("", |o| o.text.as_str()) != new.text {
                edits.push(Edit::Text {
                    id: *id,
                    text: new.text.clone(),
                });
            }
        }
        // Places after every element exists.
        for (id, new) in &next {
            let same = self
                .shadow
                .get(id)
                .is_some_and(|o| o.children == new.children);
            let moved = fresh.contains(id) || new.children.iter().any(|c| fresh.contains(c));
            if (!same || moved) && !(new.children.is_empty() && fresh.contains(id)) {
                edits.push(Edit::Children {
                    parent: Some(*id),
                    children: new.children.clone(),
                });
            }
        }
        if fresh.contains(&root) {
            edits.push(Edit::Children {
                parent: None,
                children: vec![root],
            });
        }
        let now: HashSet<u64> = next.iter().map(|(id, _)| *id).collect();
        let mut gone: Vec<u64> = self
            .shadow
            .keys()
            .copied()
            .filter(|id| !now.contains(id))
            .collect();
        gone.sort_unstable();
        edits.extend(gone.into_iter().map(Edit::Remove));

        let focus = [at, update.focus.0]
            .into_iter()
            .find(|f| *f != root && now.contains(f));
        if focus != self.focus || focus.is_some_and(|f| fresh.contains(&f)) {
            self.focus = focus;
            edits.push(Edit::Focus(focus));
        }
        for (urgent, said) in [(false, polite), (true, urgent)] {
            if !said.is_empty() {
                edits.push(Edit::Announce {
                    urgent,
                    text: said.join(" "),
                });
            }
        }
        self.shadow = next.into_iter().collect();
        self.started = true;
        edits
    }
}

#[cfg(test)]
mod tests;
