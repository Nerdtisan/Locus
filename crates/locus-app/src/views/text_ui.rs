// SPDX-License-Identifier: AGPL-3.0-or-later

//! Text tool settings and the font picker (SPEC §9, #180).
//!
//! The same controls serve the Text tool (settings for the next text placed),
//! the Text dialog and the inspector (editing a placed text, #222). Fonts
//! come from three places: bundled, fonts the user added (kept between
//! sessions, `crate::font_store`), and installed system fonts on desktop only
//! (a browser cannot list them). The font list is resizable, searchable,
//! filtered by where the font comes from, and previews each font in its own
//! face (design §6.5). The document keeps only a font
//! *reference* plus cached geometry (ADR 0012), so a missing font degrades to
//! "pick another font to edit", never to broken output.

use crate::theme::LengthField as _;
use locus_doc::{DocError, TextData};
use locus_geom::Vec2;
use locus_text::{Align, BundledFont, FontLibrary, FontProvider, FontRef, TextStyle};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Everything a text needs besides its geometry: what the user edits.
#[derive(Debug, Clone, PartialEq)]
pub struct TextSettings {
    pub content: String,
    pub font: FontRef,
    pub size: f64,
    pub align: Align,
    pub line_spacing: f64,
    /// Letter spacing in mm (#222).
    pub tracking: f64,
    /// Make regions of the letters (#538).
    pub regions: bool,
    /// Cut the letters out of the regions behind them (#564).
    pub cut_out: bool,
}

impl Default for TextSettings {
    fn default() -> Self {
        Self {
            content: "Text".to_owned(),
            font: FontRef::bundled(BundledFont::Figtree),
            size: 10.0,
            align: Align::Left,
            line_spacing: 1.0,
            tracking: 0.0,
            regions: false,
            cut_out: false,
        }
    }
}

impl TextSettings {
    pub fn from_data(t: &TextData) -> Self {
        Self {
            content: t.content.clone(),
            font: t.font.clone(),
            size: t.size,
            align: t.align,
            line_spacing: t.line_spacing,
            tracking: t.tracking,
            regions: t.create_regions,
            cut_out: t.cut_out,
        }
    }

    /// Lay the text out with the fonts available now.
    pub fn to_data(&self, fonts: &dyn FontProvider) -> Result<TextData, DocError> {
        let t = TextData::new(
            &self.content,
            self.font.clone(),
            self.size,
            self.align,
            self.line_spacing,
            fonts,
        )?;
        if self.tracking == 0.0 && !self.regions && !self.cut_out {
            Ok(t)
        } else {
            t.edited(fonts, |t| {
                t.tracking = self.tracking;
                t.create_regions = self.regions;
                t.cut_out = self.cut_out;
            })
        }
    }
}

impl TextSettings {
    /// `stored` with these settings applied, laid out again (#415). Unlike
    /// [`TextSettings::to_data`], which makes a new text, this keeps what
    /// the settings don't cover: text on a path stays on its path (same
    /// path, side, offset and flip) with its glyphs laid out anew.
    pub fn apply_to(
        &self,
        stored: &TextData,
        fonts: &dyn FontProvider,
    ) -> Result<TextData, DocError> {
        stored.edited(fonts, |t| {
            t.content.clone_from(&self.content);
            t.font = self.font.clone();
            t.size = self.size;
            t.align = self.align;
            t.line_spacing = self.line_spacing;
            t.tracking = self.tracking;
            t.create_regions = self.regions;
            t.cut_out = self.cut_out;
        })
    }
}

/// What a frame of editing changed.
#[derive(Debug, Default, Clone, Copy)]
pub struct Edited {
    /// The content text changed (not yet committed).
    pub content: bool,
    /// The content field lost focus: commit it.
    pub content_done: bool,
    /// Font, size, alignment or spacing changed: commit now.
    pub style: bool,
}

impl Edited {
    pub fn commit(self) -> bool {
        self.style || self.content_done
    }
}

/// Loaded fonts and the picker's transient state.
/// Which fonts the list shows (design §6.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontKind {
    All,
    System,
    Bundled,
    Custom,
}

impl FontKind {
    const ALL: [FontKind; 4] = [
        FontKind::All,
        FontKind::System,
        FontKind::Bundled,
        FontKind::Custom,
    ];

    fn label(self) -> &'static str {
        match self {
            FontKind::All => "All",
            FontKind::System => "System",
            FontKind::Bundled => "Bundled",
            FontKind::Custom => "Custom",
        }
    }
}

/// A font's name drawn in its own face, as polylines in em units (y up).
type Preview = Option<Arc<Vec<Vec<Vec2>>>>;

pub struct FontCatalog {
    pub library: FontLibrary,
    filter: String,
    kind: FontKind,
    /// Previews made so far (a font is laid out once, when first shown).
    previews: RefCell<BTreeMap<FontRef, Preview>>,
    /// Last problem loading a font file, shown under the picker.
    pub notice: Option<String>,
    #[cfg(target_arch = "wasm32")]
    web: web::Pick,
    #[cfg(target_arch = "wasm32")]
    store: crate::font_store::web::Store,
}

impl std::fmt::Debug for FontCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontCatalog").finish_non_exhaustive()
    }
}

impl FontCatalog {
    /// No system fonts and no browser picker: what a headless canvas (tests,
    /// first frame) has until the app installs the real catalog.
    pub fn headless() -> Self {
        Self {
            library: FontLibrary::new(),
            filter: String::new(),
            kind: FontKind::All,
            previews: RefCell::new(BTreeMap::new()),
            notice: None,
            #[cfg(target_arch = "wasm32")]
            web: web::Pick::new(&egui::Context::default()),
            #[cfg(target_arch = "wasm32")]
            store: crate::font_store::web::Store::open(&egui::Context::default()),
        }
    }

    pub fn new(ctx: &egui::Context) -> Self {
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut library = FontLibrary::new();
        #[cfg(not(target_arch = "wasm32"))]
        library.set_system_source(Box::new(crate::os_fonts::SystemFonts::start(system::scan)));
        // Fonts added in earlier sessions (#222). A file that no longer
        // parses is skipped, never fatal.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = crate::font_store::dir() {
            for (name, bytes) in crate::font_store::load_all(&dir) {
                let _ = library.add_user_font_bytes(&name, bytes);
            }
        }
        #[cfg(target_arch = "wasm32")]
        let web = web::Pick::new(ctx);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = ctx;
        Self {
            library,
            filter: String::new(),
            kind: FontKind::All,
            previews: RefCell::new(BTreeMap::new()),
            notice: None,
            #[cfg(target_arch = "wasm32")]
            web,
            #[cfg(target_arch = "wasm32")]
            store: crate::font_store::web::Store::open(ctx),
        }
    }

    /// A font file picked in the browser arrives asynchronously.
    pub fn poll(&mut self) -> Option<FontRef> {
        #[cfg(target_arch = "wasm32")]
        {
            // Fonts kept from earlier sessions arrive first, quietly.
            while let Some((name, bytes)) = self.store.poll() {
                let _ = self.library.add_user_font_bytes(&name, bytes);
            }
            let (name, bytes) = self.web.poll()?;
            self.add_file(&name, bytes)
        }
        #[cfg(not(target_arch = "wasm32"))]
        None
    }

    /// Add a font file: checked first, then kept for later sessions under a
    /// safe name, which is also the name documents refer to it by.
    fn add_file(&mut self, name: &str, bytes: Vec<u8>) -> Option<FontRef> {
        let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
        let stem = crate::font_store::safe_stem(stem);
        let kept = bytes.clone();
        match self.library.add_user_font_bytes(&stem, bytes) {
            Ok(r) => {
                self.notice = None;
                self.previews.borrow_mut().remove(&r);
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(dir) = crate::font_store::dir()
                    && let Err(e) = crate::font_store::save(&dir, &stem, &kept)
                {
                    self.notice = Some(format!("Added for this session only. {e}"));
                }
                #[cfg(target_arch = "wasm32")]
                crate::font_store::web::Store::save(&stem, kept);
                Some(r)
            }
            Err(_) => {
                self.notice = Some("That file is not a usable font.".to_owned());
                None
            }
        }
    }

    /// Remove an added font, here and from the store.
    fn remove(&mut self, name: &str) {
        self.library.remove_user_font(name);
        self.previews
            .borrow_mut()
            .remove(&FontRef::File(name.to_owned()));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = crate::font_store::dir() {
            crate::font_store::remove(&dir, name);
        }
        #[cfg(target_arch = "wasm32")]
        crate::font_store::web::Store::remove(name);
    }

    /// The list's rows: (font, name, tag), filtered by kind and search.
    fn rows(&self) -> Vec<(FontRef, String, &'static str)> {
        let needle = self.filter.trim().to_lowercase();
        let want = |k: FontKind| self.kind == FontKind::All || self.kind == k;
        let mut v = Vec::new();
        if want(FontKind::Bundled) {
            for f in BundledFont::ALL {
                let tag = if f.is_single_line() {
                    "Single-line"
                } else {
                    "Bundled"
                };
                v.push((FontRef::bundled(f), f.display_name().to_owned(), tag));
            }
        }
        if want(FontKind::Custom) {
            for n in self.library.user_fonts() {
                v.push((FontRef::File(n.to_owned()), n.to_owned(), "Custom"));
            }
        }
        if want(FontKind::System) {
            for f in self.library.system_families() {
                v.push((FontRef::System(f.clone()), f, "System"));
            }
        }
        v.retain(|(_, name, _)| needle.is_empty() || name.to_lowercase().contains(&needle));
        v
    }

    /// `name` laid out in `font`, once (None if the font can't be loaded).
    fn preview(&self, font: &FontRef, name: &str) -> Preview {
        if let Some(p) = self.previews.borrow().get(font) {
            return p.clone();
        }
        let style = TextStyle {
            size: 1.0,
            ..TextStyle::default()
        };
        let p = self
            .library
            .resolve(font)
            .and_then(|f| f.layout(name, &style).ok())
            .map(|g| {
                Arc::new(
                    g.contours
                        .iter()
                        .map(|c| {
                            let mut pts = vec![c.start];
                            for k in c.cubics() {
                                pts.extend(k.flatten(0.01).into_iter().skip(1));
                            }
                            pts
                        })
                        .collect(),
                )
            });
        self.previews.borrow_mut().insert(font.clone(), p.clone());
        p
    }

    /// "Load font file…": a dialog on desktop, the browser's picker on the web.
    fn load_file(&mut self) -> Option<FontRef> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (name, bytes) = match system::pick_font_file() {
                Ok(Some(v)) => v,
                Ok(None) => return None,
                Err(msg) => {
                    self.notice = Some(msg);
                    return None;
                }
            };
            self.add_file(&name, bytes)
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.web.start();
            None
        }
    }

    /// Is this font unavailable right now?
    pub fn missing(&self, font: &FontRef) -> bool {
        self.library.resolve(font).is_none()
    }
}

/// The text controls. Returns what changed; `content_enabled` is false while
/// the text's font is missing (the content can't be re-laid out then).
pub fn controls(
    ui: &mut egui::Ui,
    s: &mut TextSettings,
    cat: &mut FontCatalog,
    content_enabled: bool,
    multiline_rows: usize,
    focus: bool,
) -> Edited {
    let mut out = Edited::default();
    ui.add_enabled_ui(content_enabled, |ui| {
        let out_edit = egui::TextEdit::multiline(&mut s.content)
            .desired_rows(multiline_rows)
            .desired_width(300.0)
            .hint_text("Text")
            .show(ui);
        let r = crate::theme::named(out_edit.response.response.clone(), "Text content");
        if focus {
            // Just placed or double-clicked: the content is selected, so
            // typing replaces it (design §6.5).
            r.request_focus();
            let mut state = out_edit.state;
            let end = s.content.chars().count();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(end),
                )));
            state.store(ui.ctx(), r.id);
        }
        out.content = r.changed();
        // Commit on focus loss or Ctrl+Enter (clicking blank panel space does not drop focus in egui).
        out.content_done = (r.lost_focus() && !ui.input(|i| i.key_pressed(egui::Key::Escape)))
            || (r.has_focus()
                && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter)));
    });
    if let Some(f) = cat.poll() {
        s.font = f;
        out.style = true;
    }
    out.style |= font_picker(ui, s, cat);
    egui::Grid::new(ui.scope_id().with("text-style"))
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Height");
            let r = ui
                .add(
                    egui::DragValue::new(&mut s.size)
                        .range(0.1..=10_000.0)
                        .speed(0.1)
                        .length(crate::theme::units(ui)),
                )
                .on_hover_text("Font size (the em height)");
            out.style |= crate::theme::named(r, "Height").changed();
            ui.end_row();
            ui.label("Alignment");
            let aligns = [
                (Align::Left, "Left"),
                (Align::Center, "Centre"),
                (Align::Right, "Right"),
            ];
            if let Some(a) = crate::theme::segmented(ui, s.align, &aligns) {
                s.align = a;
                out.style = true;
            }
            ui.end_row();
            ui.label("Line spacing");
            let r = ui.add(
                egui::DragValue::new(&mut s.line_spacing)
                    .range(0.2..=10.0)
                    .speed(0.01)
                    .prefix("× "),
            );
            out.style |= crate::theme::named(r, "Line spacing").changed();
            ui.end_row();
            ui.label("Letter spacing");
            let r = ui
                .add(
                    // A draggable box like Height and Line spacing (#491):
                    // no slider, no 10 mm cap; bounded as the document
                    // bounds tracking (|tracking| ≤ the largest text size).
                    egui::DragValue::new(&mut s.tracking)
                        .range(-locus_doc::text::MAX_TEXT_SIZE..=locus_doc::text::MAX_TEXT_SIZE)
                        .speed(0.05)
                        .length(crate::theme::units(ui)),
                )
                .on_hover_text("Space added between letters (tracking): drag, or click to type; negative tightens");
            out.style |= crate::theme::named(r, "Letter spacing").changed();
            ui.end_row();
        });
    out.style |= regions_row(ui, s, cat);
    if let Some(n) = &cat.notice {
        ui.colored_label(ui.visuals().warn_fg_color, n);
    }
    out
}

/// The Create regions toggle (#538), off with its reason for a font that
/// has no closed outlines.
fn regions_row(ui: &mut egui::Ui, s: &mut TextSettings, cat: &FontCatalog) -> bool {
    let single = cat
        .library
        .resolve(&s.font)
        .is_some_and(|f| f.is_single_line());
    let r = ui
        .add_enabled_ui(!single, |ui| {
            crate::theme::checkbox(ui, &mut s.regions, "Create regions").on_hover_text(
                "Each letter is a region, with the insides of letters like \"o\" open: \
                 fill it, or use it in booleans. The letters keep their fills when you edit the words.",
            )
        })
        .inner;
    if single {
        ui.weak("Single-line fonts have no closed outlines to make regions from.");
    }
    let mut changed = r.changed();
    // Over the shapes behind, or cut out of them (#564).
    if s.regions && !single {
        crate::theme::whole_controls(ui, |ui| {
            ui.label("Shapes behind");
            let pick = crate::theme::segmented(
                ui,
                s.cut_out,
                &[(false, "Separate"), (true, "Cut out")],
            );
            if let Some(v) = pick.filter(|v| *v != s.cut_out) {
                s.cut_out = v;
                changed = true;
            }
        })
        .response
        .on_hover_text(
            "Separate: letters are painted over filled shapes. Cut out: filled shapes on this layer get letter-shaped holes.",
        );
    }
    changed
}

/// Height of one row in the font list, points.
const ROW_PT: f32 = 26.0;
/// The list's height: remembered per user (egui's persisted memory).
const LIST_HEIGHT_DEFAULT: f32 = 180.0;
/// One press of Up or Down on the list's grip.
const LIST_HEIGHT_KEY_STEP: f32 = 40.0;
const LIST_HEIGHT_MIN: f32 = 80.0;
const LIST_HEIGHT_MAX: f32 = 900.0;

/// The font list (design §6.5): a search box, an All / System / Bundled /
/// Custom filter, then a resizable list with each font in its own face and
/// a tag saying where it comes from. "Add font…" loads a file; added fonts
/// can be removed. Returns whether the font changed.
fn font_picker(ui: &mut egui::Ui, s: &mut TextSettings, cat: &mut FontCatalog) -> bool {
    let mut changed = false;
    let missing = cat.missing(&s.font);
    let list_id = ui.scope_id().with("font-list-keys");
    crate::theme::form_row(ui, "Font", |ui| {
        ui.strong(if missing {
            format!("{} (missing)", s.font.display_name())
        } else {
            s.font.display_name()
        });
    });
    ui.horizontal_wrapped(|ui| {
        let search_id = list_id.with("search");
        // Before the field sees the keys, or it keeps Home and End.
        ListKeys::leave_search(ui, list_id, search_id, &cat.filter);
        let r = ui.add(
            egui::TextEdit::singleline(&mut cat.filter)
                .id(search_id)
                .hint_text("Search fonts")
                .desired_width(140.0),
        );
        crate::theme::named(r, "Search fonts");
        for k in FontKind::ALL {
            if k == FontKind::System && !cat.library.has_system_fonts() {
                continue;
            }
            let r = ui.selectable_value(&mut cat.kind, k, k.label());
            if k == FontKind::System {
                // #477: the OS's list, including session-activated fonts.
                r.on_hover_text(
                    "Fonts installed on this computer, as the system lists them. Adobe Fonts appear while Creative Cloud is running and has them activated; documents keep only the font's name, never the font.",
                );
            }
        }
    });
    let id = ui.scope_id().with("font-list-height");
    let mut height = ui.data_mut(|d| *d.get_persisted_mut_or(id, LIST_HEIGHT_DEFAULT));
    let rows = cat.rows();
    let mut remove = None;
    let frame = egui::Frame::group(ui.style());
    let mut keys = ListKeys::begin(ui, list_id, &frame, height, &rows, &s.font);
    if let Some(font) = keys.picked.take()
        && s.font != font
    {
        s.font = font;
        changed = true;
    }
    frame.show(ui, |ui| {
        ui.set_min_height(height);
        ui.set_max_height(height);
        let mut area = egui::ScrollArea::vertical()
            .id_salt("font-list")
            .auto_shrink([false, false]);
        if let Some(y) = keys.scroll_to.take() {
            area = area.vertical_scroll_offset(y);
        }
        let shown = area.show_rows(ui, ROW_PT, rows.len(), |ui, range| {
            for (font, name, tag) in &rows[range] {
                let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), ROW_PT));
                // Clickable but no Tab stop: the list is one stop and
                // the arrows move inside it (#722). The id is the font's,
                // so scrolling doesn't hand a row's id to another font.
                let resp = ui.interact(rect, list_id.with((*tag, name)), egui::Sense::CLICK);
                let selected = s.font == *font;
                resp.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::Button,
                        true,
                        selected,
                        format!("{name}, {tag}"),
                    )
                });
                let vis = ui.visuals();
                if selected {
                    ui.painter().rect_filled(rect, 3.0, vis.selection.bg_fill);
                } else if resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, 3.0, vis.widgets.hovered.weak_bg_fill);
                }
                let fg = if selected {
                    vis.selection.stroke.color
                } else {
                    vis.text_color()
                };
                // The tag, right-aligned; Custom rows also get a remove ✕.
                let mut right = rect.right() - 6.0;
                if *tag == "Custom" {
                    let x = egui::Rect::from_center_size(
                        egui::pos2(right - 8.0, rect.center().y),
                        egui::vec2(16.0, 16.0),
                    );
                    let xr = ui.interact(x, resp.id.with("remove"), egui::Sense::CLICK);
                    ui.painter().text(
                        x.center(),
                        egui::Align2::CENTER_CENTER,
                        "✕",
                        egui::FontId::proportional(12.0),
                        if xr.hovered() {
                            vis.error_fg_color
                        } else {
                            vis.weak_text_color()
                        },
                    );
                    if xr.on_hover_text("Remove this font").clicked() {
                        remove = Some(name.clone());
                    }
                    right -= 22.0;
                }
                let tag_rect = ui.painter().text(
                    egui::pos2(right, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    *tag,
                    egui::FontId::proportional(10.0),
                    vis.weak_text_color(),
                );
                // The name in its own face, or in the UI font when the
                // font can't be drawn here.
                let left = egui::pos2(rect.left() + 6.0, rect.bottom() - 7.0);
                let drawn = cat.preview(font, name).is_some_and(|p| {
                    let em = 15.0_f32;
                    let clip = ui.painter().with_clip_rect(egui::Rect::from_min_max(
                        rect.min,
                        egui::pos2(tag_rect.left() - 6.0, rect.max.y),
                    ));
                    for line in p.iter() {
                        let pts: Vec<egui::Pos2> = line
                            .iter()
                            .map(|q| left + egui::vec2(q.x as f32 * em, -(q.y as f32) * em))
                            .collect();
                        clip.add(egui::Shape::line(pts, egui::Stroke::new(1.1, fg)));
                    }
                    !p.is_empty()
                });
                if !drawn {
                    ui.painter().text(
                        egui::pos2(rect.left() + 6.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        name,
                        egui::FontId::proportional(14.0),
                        fg,
                    );
                }
                if keys.focused && keys.highlight.as_ref() == Some(font) {
                    ui.painter().rect_stroke(
                        rect,
                        3.0,
                        ui.visuals().selection.stroke,
                        egui::StrokeKind::Inside,
                    );
                }
                let resp = resp.on_hover_text(name.as_str());
                if resp.clicked() {
                    keys.arm(ui);
                }
                if resp.clicked() && !selected {
                    s.font = font.clone();
                    changed = true;
                }
            }
        });
        keys.shown(
            ui,
            shown.state.clamped_offset().y,
            shown.inner_rect.height(),
        );
    });
    // Resize: drag the grip under the list, or ⤢ Taller.
    crate::theme::whole_controls(ui, |ui| {
        let (grip, r) = ui.allocate_exact_size(egui::vec2(60.0, 10.0), egui::Sense::drag());
        // A Tab stop (#642): it shows the focus and Up / Down resize.
        if r.has_focus() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    r.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            ui.input_mut(|i| {
                use egui::{Key as K, Modifiers as M};
                if i.consume_key(M::NONE, K::ArrowDown) {
                    height += LIST_HEIGHT_KEY_STEP;
                }
                if i.consume_key(M::NONE, K::ArrowUp) {
                    height -= LIST_HEIGHT_KEY_STEP;
                }
            });
            ui.painter().rect_stroke(
                grip,
                3.0,
                ui.visuals().selection.stroke,
                egui::StrokeKind::Outside,
            );
        }
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Splitter, true, "Font list height"));
        ui.painter().hline(
            grip.x_range(),
            grip.center().y,
            egui::Stroke::new(2.0, ui.visuals().weak_text_color()),
        );
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        height += r.on_hover_text("Drag to resize the list").drag_delta().y;
        let mut remove_button = None;
        if ui.small_button("↕ Taller").clicked() {
            height += 160.0;
        }
        if ui
            .button("Add font…")
            .on_hover_text(
                "Load a .ttf, .otf, .ttc or single-line .svg font; it is kept for next time",
            )
            .clicked()
            && let Some(r) = cat.load_file()
        {
            s.font = r;
            changed = true;
        }
        // The keyboard's way to the ✕ (#722), for the highlighted font.
        if let Some((_, name, _)) = rows
            .iter()
            .find(|(f, _, tag)| *tag == "Custom" && keys.highlight.as_ref() == Some(f))
            && {
                let r = ui
                    .button("Remove font")
                    .on_hover_text(format!("Remove {name}"));
                remove_button = Some(r.id);
                r.clicked()
            }
        {
            keys.ask(ui, Some(name.clone()));
        }
        ui.data_mut(|d| d.insert_temp(list_id.with("remove-button"), remove_button));
    });
    if let Some(name) = keys.asking(ui) {
        ui.label(format!("Remove {name}? This can't be undone."));
        crate::theme::whole_controls(ui, |ui| {
            let cancel = ui.button("Cancel");
            if cancel.clicked() {
                keys.ask(ui, None);
                // The question goes, and the focus would go with it (#642).
                let back: Option<egui::Id> = ui
                    .data(|d| d.get_temp(list_id.with("remove-button")))
                    .flatten();
                if let Some(back) = back.filter(|_| cancel.has_focus()) {
                    ui.memory_mut(|m| m.request_focus(back));
                }
            }
            let yes = egui::RichText::new("Remove").color(ui.visuals().error_fg_color);
            let yes = ui.button(yes);
            if yes.clicked() {
                if yes.has_focus() {
                    ui.memory_mut(|m| m.request_focus(list_id));
                }
                keys.ask(ui, None);
                remove = Some(name.clone());
            }
        });
    }
    height = height.clamp(LIST_HEIGHT_MIN, LIST_HEIGHT_MAX);
    ui.data_mut(|d| d.insert_persisted(id, height));
    if let Some(name) = remove {
        cat.remove(&name);
    }
    if missing {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "Font not available here: the saved outlines still export. Pick another font to edit.",
        );
    }
    changed
}

type FontRow = (FontRef, String, &'static str);

/// The font list's keyboard state (#722). The list is one Tab stop: the
/// arrows, Page Up / Down, Home and End move a highlight and Enter or Space
/// pick it, so looking through the list changes nothing.
struct ListKeys {
    id: egui::Id,
    focused: bool,
    highlight: Option<FontRef>,
    picked: Option<FontRef>,
    scroll_to: Option<f32>,
}

#[derive(Clone, Default)]
struct ListMemory {
    highlight: Option<FontRef>,
    focused: bool,
    offset: f32,
    viewport: f32,
    /// The custom font "Remove font" is asking about.
    asking: Option<String>,
    /// A font was clicked and nothing has been clicked since: the list
    /// takes the keys while nothing else has the focus. It isn't given the
    /// focus itself, which would hold back Ctrl+Z and the other shortcuts.
    armed: bool,
    /// Home (false) or End (true), pressed in the search box.
    jump: Option<bool>,
}

impl ListKeys {
    /// Down from the search box enters the list; so do Home and End, once
    /// the caret is already where they would put it.
    fn leave_search(ui: &egui::Ui, id: egui::Id, search: egui::Id, text: &str) {
        if !ui.memory(|m| m.has_focus(search)) {
            return;
        }
        let caret =
            egui::TextEdit::load_state(ui.ctx(), search).and_then(|s| s.cursor.char_range());
        let len = text.chars().count();
        let at = |to: usize| {
            text.is_empty() || caret.is_some_and(|c| c.is_empty() && c.primary.index.0 == to)
        };
        let (home, end) = (at(0), at(len));
        let (enter, jump) = ui.input_mut(|i| {
            use egui::{Key as K, Modifiers as M};
            if i.consume_key(M::NONE, K::ArrowDown) {
                (true, None)
            } else if home && i.consume_key(M::NONE, K::Home) {
                (true, Some(false))
            } else if end && i.consume_key(M::NONE, K::End) {
                (true, Some(true))
            } else {
                (false, None)
            }
        });
        if enter {
            ui.data_mut(|d| d.get_temp_mut_or_default::<ListMemory>(id).jump = jump);
            ui.memory_mut(|m| {
                m.request_focus(id);
                m.move_focus(egui::FocusDirection::None);
            });
        }
    }

    /// A font was clicked: the list's keys work from here.
    fn arm(&self, ui: &egui::Ui) {
        ui.data_mut(|d| d.get_temp_mut_or_default::<ListMemory>(self.id).armed = true);
    }

    fn begin(
        ui: &mut egui::Ui,
        id: egui::Id,
        frame: &egui::Frame,
        height: f32,
        rows: &[FontRow],
        current: &FontRef,
    ) -> Self {
        let size = egui::vec2(ui.available_width(), height) + frame.total_margin().sum();
        let rect = egui::Rect::from_min_size(ui.cursor().min, size);
        let resp = ui.interact(rect, id, egui::Sense::focusable_noninteractive());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ListBox, true, "Font list"));
        let mem: ListMemory = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let pressed_outside = ui.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_none_or(|p| !rect.intersect(ui.clip_rect()).contains(p))
        });
        let armed = mem.armed && !pressed_outside;
        let focused = resp.has_focus() || (armed && ui.memory(|m| m.focused().is_none()));
        let mut keys = Self {
            id,
            focused,
            highlight: mem.highlight,
            picked: None,
            scroll_to: None,
        };
        let at = |f: &FontRef| rows.iter().position(|r| r.0 == *f);
        if focused && !rows.is_empty() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            let was = keys.highlight.as_ref().and_then(at);
            let start = if mem.focused { was } else { None };
            let mut i = start.or_else(|| at(current)).unwrap_or(0);
            let pitch = ROW_PT + ui.spacing().item_spacing.y;
            let page = ((mem.viewport / pitch) as usize).max(1);
            let last = rows.len() - 1;
            let mut moved = start.is_none();
            let mut pick = false;
            ui.input_mut(|input| {
                use egui::{Key as K, Modifiers as M};
                let mut hit = |k| input.consume_key(M::NONE, k);
                let to = if hit(K::ArrowDown) {
                    Some(i + 1)
                } else if hit(K::ArrowUp) {
                    Some(i.saturating_sub(1))
                } else if hit(K::PageDown) {
                    Some(i + page)
                } else if hit(K::PageUp) {
                    Some(i.saturating_sub(page))
                } else if hit(K::Home) {
                    Some(0)
                } else if hit(K::End) {
                    Some(last)
                } else {
                    None
                };
                if let Some(to) = to {
                    i = to.min(last);
                    moved = true;
                }
                pick = hit(K::Enter) || hit(K::Space);
            });
            if let Some(end) = mem.jump {
                i = if end { last } else { 0 };
                moved = true;
            }
            let font = rows[i].0.clone();
            if pick {
                keys.picked = Some(font.clone());
            }
            keys.highlight = Some(font);
            if moved {
                let top = i as f32 * pitch;
                if top < mem.offset {
                    keys.scroll_to = Some(top);
                } else if top + ROW_PT > mem.offset + mem.viewport {
                    keys.scroll_to = Some(top + ROW_PT - mem.viewport);
                }
            }
        }
        if resp.has_focus() {
            ui.painter().rect_stroke(
                rect,
                4.0,
                ui.visuals().selection.stroke,
                egui::StrokeKind::Outside,
            );
        }
        ui.data_mut(|d| {
            let m: &mut ListMemory = d.get_temp_mut_or_default(id);
            m.highlight = keys.highlight.clone();
            m.focused = focused;
            m.armed = armed;
            m.jump = None;
        });
        keys
    }

    fn shown(&self, ui: &egui::Ui, offset: f32, viewport: f32) {
        ui.data_mut(|d| {
            let m: &mut ListMemory = d.get_temp_mut_or_default(self.id);
            m.offset = offset;
            m.viewport = viewport;
        });
    }

    fn ask(&self, ui: &egui::Ui, name: Option<String>) {
        ui.data_mut(|d| {
            d.get_temp_mut_or_default::<ListMemory>(self.id).asking = name;
        });
        ui.ctx().request_repaint();
    }

    fn asking(&self, ui: &egui::Ui) -> Option<String> {
        ui.data(|d| d.get_temp::<ListMemory>(self.id))?.asking
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod system {
    //! The platform's font folders, walked for font files by file stem.
    //! Since #477 the OS lists the fonts (`crate::os_fonts`); this scan is
    //! the fallback where the OS lists none, and keeps the file-stem names
    //! that documents saved before #477 store loading.

    use crate::os_fonts::MAX_FONT_BYTES;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    const MAX_DEPTH: usize = 4;

    /// Font files in the platform's font folders, by file stem.
    pub fn scan() -> BTreeMap<String, PathBuf> {
        let mut files = BTreeMap::new();
        for dir in font_dirs() {
            walk(&dir, 0, &mut files);
        }
        files
    }

    fn env_dir(var: &str) -> Option<PathBuf> {
        std::env::var_os(var).map(PathBuf::from)
    }

    fn font_dirs() -> Vec<PathBuf> {
        let mut v = Vec::new();
        if cfg!(windows) {
            v.push(
                env_dir("WINDIR")
                    .unwrap_or_else(|| "C:\\Windows".into())
                    .join("Fonts"),
            );
            if let Some(l) = env_dir("LOCALAPPDATA") {
                v.push(l.join("Microsoft").join("Windows").join("Fonts"));
            }
        } else if cfg!(target_os = "macos") {
            v.push("/System/Library/Fonts".into());
            v.push("/Library/Fonts".into());
            if let Some(h) = env_dir("HOME") {
                v.push(h.join("Library").join("Fonts"));
            }
        } else {
            v.push("/usr/share/fonts".into());
            v.push("/usr/local/share/fonts".into());
            if let Some(h) = env_dir("HOME") {
                v.push(h.join(".local").join("share").join("fonts"));
                v.push(h.join(".fonts"));
            }
        }
        v
    }

    fn is_font(p: &Path) -> bool {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            ["ttf", "otf", "ttc"]
                .iter()
                .any(|x| e.eq_ignore_ascii_case(x))
        })
    }

    fn walk(dir: &Path, depth: usize, out: &mut BTreeMap<String, PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(ty) = entry.file_type() else { continue };
            if ty.is_dir() {
                if depth < MAX_DEPTH {
                    walk(&p, depth + 1, out);
                }
            } else if is_font(&p)
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
            {
                out.entry(stem.to_owned()).or_insert(p);
            }
        }
    }

    /// The "Load font file…" dialog. `Ok(None)` = cancelled. Messages never
    /// include paths.
    pub fn pick_font_file() -> Result<Option<(String, Vec<u8>)>, String> {
        let Some(path) = crate::owner::file_dialog()
            .add_filter("Fonts", &["ttf", "otf", "ttc", "svg"])
            .pick_file()
        else {
            return Ok(None);
        };
        let io = |e: std::io::Error| format!("Could not read the font ({}).", e.kind());
        let meta = std::fs::metadata(&path).map_err(io)?;
        if meta.len() > MAX_FONT_BYTES {
            return Err("That font file is too large.".to_owned());
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("font")
            .to_owned();
        Ok(Some((name, std::fs::read(&path).map_err(io)?)))
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    //! Browser font picker; the bytes arrive asynchronously (see `text_web.js`).

    use std::sync::mpsc::{Receiver, Sender, channel};
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(module = "/src/views/text_web.js")]
    extern "C" {
        #[wasm_bindgen(catch)]
        async fn pick_font() -> Result<JsValue, JsValue>;
        fn take_font() -> Vec<u8>;
    }

    pub struct Pick {
        tx: Sender<(String, Vec<u8>)>,
        rx: Receiver<(String, Vec<u8>)>,
        ctx: egui::Context,
    }

    impl Pick {
        pub fn new(ctx: &egui::Context) -> Self {
            let (tx, rx) = channel();
            Self {
                tx,
                rx,
                ctx: ctx.clone(),
            }
        }

        pub fn start(&self) {
            let tx = self.tx.clone();
            let ctx = self.ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                if let Ok(v) = pick_font().await
                    && let Some(name) = v.as_string()
                {
                    let _ = tx.send((name, take_font()));
                    ctx.request_repaint();
                }
            });
        }

        pub fn poll(&mut self) -> Option<(String, Vec<u8>)> {
            self.rx.try_recv().ok()
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod spacing_tests {
    use super::*;
    use crate::testutil::Cleared as _;

    /// #491: Letter spacing is a draggable box like Height and Line
    /// spacing: no slider, and no 10 mm cap on what it shows or keeps.
    #[test]
    fn letter_spacing_has_no_slider_and_no_cap() {
        use egui::accesskit::Role;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut cat = FontCatalog::new(&ctx);
        let mut s = TextSettings {
            tracking: 13.5,
            ..TextSettings::default()
        };
        let mut run = || {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = controls(ui, &mut s, &mut cat, true, 2, false);
            })
            .cleared()
        };
        let _ = run();
        let out = run();
        let tree = out
            .platform_output
            .accesskit_update
            .expect("accesskit tree");
        assert!(
            !tree.nodes.iter().any(|(_, n)| n.role() == Role::Slider),
            "no slider in the text controls"
        );
        assert_eq!(s.tracking, 13.5);
    }
}

/// What the Text dialog or Inspector is showing for one text.
#[derive(Clone)]
pub(crate) struct TextBuffer {
    pub id: locus_doc::EntityId,
    /// The controls' values, including an edit that isn't committed yet.
    pub shown: TextSettings,
    /// The stored text when the controls were last drawn.
    pub stored: TextSettings,
}

/// Debug builds only: see `app::clicks` (#743).
#[cfg(all(test, debug_assertions, not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used)]
mod font_list_keys {
    use super::*;
    use crate::testutil::Cleared as _;
    use egui::{Event, Key, Modifiers, Pos2, Rect, vec2};

    struct Rig {
        ctx: egui::Context,
        s: TextSettings,
        cat: FontCatalog,
        list: Option<egui::Id>,
        width: f32,
        texts: Vec<(String, f32, usize)>,
    }

    impl Rig {
        fn new() -> Self {
            let ctx = egui::Context::default();
            ctx.all_styles_mut(|s| s.debug.show_interactive_widgets = true);
            let mut cat = FontCatalog::headless();
            let ttf = include_bytes!("../../../locus-text/fonts/figtree/Figtree.ttf").to_vec();
            cat.library
                .add_user_font_bytes("locus-test-font-722", ttf)
                .unwrap();
            let s = TextSettings {
                font: cat.rows()[0].0.clone(),
                ..Default::default()
            };
            let mut rig = Self {
                ctx,
                s,
                cat,
                list: None,
                width: 600.0,
                texts: Vec::new(),
            };
            rig.frame(Vec::new());
            rig
        }

        fn frame(&mut self, events: Vec<Event>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 800.0))),
                events,
                ..Default::default()
            };
            let (s, cat, list) = (&mut self.s, &mut self.cat, &mut self.list);
            let out = self
                .ctx
                .run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        *list = Some(ui.scope_id().with("font-list-keys"));
                        font_picker(ui, s, cat);
                    });
                })
                .cleared();
            self.texts = crate::testutil::texts_of(&out.shapes);
        }

        fn key(&mut self, key: Key) {
            for pressed in [true, false] {
                self.frame(vec![Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }]);
            }
            self.frame(Vec::new());
        }

        fn focus_list(&mut self) {
            let id = self.list.unwrap();
            self.ctx.memory_mut(|m| m.request_focus(id));
            self.frame(Vec::new());
            self.frame(Vec::new());
        }

        fn memory(&self) -> ListMemory {
            self.ctx
                .data(|d| d.get_temp(self.list.unwrap()))
                .unwrap_or_default()
        }

        fn widget(&self, label: &str) -> Option<Rect> {
            self.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(_, w)| w.iter())
                    .find(|w| {
                        v.prev_pass
                            .widgets
                            .info(w.id)
                            .is_some_and(|i| i.label.as_deref() == Some(label))
                    })
                    .map(|w| w.interact_rect)
            })
        }

        fn click(&mut self, label: &str) {
            let p = self.widget(label).unwrap().center();
            let button = |pressed| Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(p)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            self.frame(Vec::new());
            self.frame(Vec::new());
        }
    }

    /// #892: the buttons under the list, and the remove question's, wrap
    /// whole in the narrowest pane.
    #[test]
    fn buttons_wrap_whole_in_a_narrow_pane() {
        use crate::testutil::{NARROWEST, assert_whole};
        let mut rig = Rig::new();
        rig.cat.kind = FontKind::Custom;
        // The panel's own margins come off the pane.
        rig.width = NARROWEST;
        rig.frame(Vec::new());
        rig.focus_list();
        assert_whole(&rig.texts, &["↕ Taller", "Add font…", "Remove font"]);
        rig.press("Remove font");
        assert_whole(&rig.texts, &["Cancel", "Remove"]);
    }

    #[test]
    fn the_list_is_entered_on_the_current_font() {
        let mut rig = Rig::new();
        let second = rig.cat.rows()[1].0.clone();
        rig.s.font = second.clone();
        rig.focus_list();
        assert_eq!(rig.memory().highlight, Some(second));
    }

    #[test]
    fn arrows_change_nothing_and_enter_picks() {
        let mut rig = Rig::new();
        let rows = rig.cat.rows();
        rig.focus_list();
        rig.key(Key::ArrowDown);
        assert_eq!(rig.memory().highlight.as_ref(), Some(&rows[1].0));
        assert_eq!(rig.s.font, rows[0].0, "looking is not picking");
        rig.key(Key::Enter);
        assert_eq!(rig.s.font, rows[1].0);
        rig.key(Key::ArrowDown);
        rig.key(Key::Space);
        assert_eq!(rig.s.font, rows[2].0);
    }

    #[test]
    fn down_from_the_search_box_enters_the_list() {
        let mut rig = Rig::new();
        rig.key(Key::Tab);
        assert_ne!(rig.ctx.memory(|m| m.focused()), rig.list);
        assert!(rig.ctx.text_edit_focused());
        rig.key(Key::ArrowDown);
        assert_eq!(rig.ctx.memory(|m| m.focused()), rig.list);
    }

    #[test]
    fn end_scrolls_the_last_font_into_view() {
        let mut rig = Rig::new();
        let rows = rig.cat.rows();
        rig.focus_list();
        rig.key(Key::End);
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        let m = rig.memory();
        assert_eq!(m.highlight.as_ref(), rows.last().map(|r| &r.0));
        let bottom = (rows.len() - 1) as f32 * (ROW_PT + 4.0) + ROW_PT;
        if bottom > m.viewport + 8.0 {
            assert!(m.offset > 0.0, "scrolled: {} of {bottom}", m.offset);
        }
        rig.key(Key::Home);
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        assert_eq!(rig.memory().offset, 0.0);
    }

    /// The owner's report on the first build: Home and End did nothing
    /// after picking a font with the mouse.
    #[test]
    fn home_and_end_work_after_clicking_a_font() {
        let mut rig = Rig::new();
        let rows = rig.cat.rows();
        rig.click(&format!("{}, {}", rows[1].1, rows[1].2));
        assert_eq!(rig.s.font, rows[1].0);
        assert!(
            rig.ctx.memory(|m| m.focused()).is_none(),
            "shortcuts like Ctrl+Z stay free"
        );
        rig.key(Key::End);
        assert_eq!(rig.memory().highlight.as_ref(), rows.last().map(|r| &r.0));
        rig.key(Key::Home);
        assert_eq!(rig.memory().highlight.as_ref(), Some(&rows[0].0));
        assert_eq!(rig.s.font, rows[1].0, "looking is not picking");
        rig.key(Key::Enter);
        assert_eq!(rig.s.font, rows[0].0);
    }

    #[test]
    fn a_click_elsewhere_takes_the_keys_back_from_the_list() {
        let mut rig = Rig::new();
        let rows = rig.cat.rows();
        rig.click(&format!("{}, {}", rows[1].1, rows[1].2));
        let p = Pos2::new(590.0, 790.0);
        let button = |pressed| Event::PointerButton {
            pos: p,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        rig.frame(vec![Event::PointerMoved(p)]);
        rig.frame(vec![button(true)]);
        rig.frame(vec![button(false)]);
        let before = rig.memory().highlight;
        rig.key(Key::End);
        assert_eq!(rig.memory().highlight, before);
    }

    #[test]
    fn home_and_end_from_the_search_box_go_to_the_list() {
        for (key, last) in [(Key::End, true), (Key::Home, false)] {
            let mut rig = Rig::new();
            let rows = rig.cat.rows();
            rig.s.font = rows[2].0.clone();
            rig.key(Key::Tab);
            assert!(rig.ctx.text_edit_focused());
            rig.key(key);
            assert_eq!(rig.ctx.memory(|m| m.focused()), rig.list);
            let want = if last { rows.last() } else { rows.first() };
            assert_eq!(rig.memory().highlight.as_ref(), want.map(|r| &r.0));
        }
    }

    #[test]
    fn home_in_a_typed_search_moves_the_caret_first() {
        let mut rig = Rig::new();
        rig.key(Key::Tab);
        rig.frame(vec![Event::Text("e".to_owned())]);
        rig.frame(Vec::new());
        assert_eq!(rig.cat.filter, "e");
        rig.key(Key::Home);
        assert!(rig.ctx.text_edit_focused(), "the caret moved; still typing");
        rig.key(Key::Home);
        assert_eq!(rig.ctx.memory(|m| m.focused()), rig.list);
    }

    impl Rig {
        fn id_of(&self, label: &str) -> egui::Id {
            self.ctx.viewport(|v| {
                let w = &v.prev_pass.widgets;
                w.layers()
                    .flat_map(|(_, all)| all.iter())
                    .find(|x| {
                        w.info(x.id)
                            .is_some_and(|i| i.label.as_deref() == Some(label))
                    })
                    .unwrap()
                    .id
            })
        }

        /// Focuses the widget called `label` and presses Space on it.
        fn press(&mut self, label: &str) {
            let id = self.id_of(label);
            self.ctx.memory_mut(|m| m.request_focus(id));
            self.frame(Vec::new());
            self.frame(Vec::new());
            self.key(Key::Space);
            self.frame(Vec::new());
        }

        fn height(&mut self) -> f32 {
            self.frame(Vec::new());
            let ctx = self.ctx.clone();
            let id = self.id_of("Font list height");
            ctx.read_response(id).unwrap().rect.top()
        }
    }

    /// #642: the grip is a Tab stop, so it has to do something there.
    #[test]
    fn the_grip_resizes_the_list_from_the_keyboard() {
        let mut rig = Rig::new();
        let start = rig.height();
        let grip = rig.id_of("Font list height");
        rig.ctx.memory_mut(|m| m.request_focus(grip));
        rig.frame(Vec::new());
        rig.frame(Vec::new());
        rig.key(Key::ArrowDown);
        let taller = rig.height();
        assert!(taller > start + 10.0, "{start} -> {taller}");
        assert_eq!(rig.ctx.memory(|m| m.focused()), Some(grip));
        rig.key(Key::ArrowUp);
        assert!((rig.height() - start).abs() < 1.0);
    }

    /// #642: Cancel on the remove question used to leave the focus to
    /// whatever came next in the dialog.
    #[test]
    fn cancel_returns_the_focus_to_remove_font() {
        let mut rig = Rig::new();
        rig.cat.kind = FontKind::Custom;
        rig.frame(Vec::new());
        rig.focus_list();
        rig.press("Remove font");
        rig.press("Cancel");
        assert!(rig.widget("Cancel").is_none());
        assert_eq!(
            rig.ctx.memory(|m| m.focused()),
            Some(rig.id_of("Remove font"))
        );
    }

    #[test]
    fn removing_from_the_keyboard_leaves_the_focus_on_the_list() {
        let mut rig = Rig::new();
        rig.cat.kind = FontKind::Custom;
        rig.frame(Vec::new());
        rig.focus_list();
        rig.press("Remove font");
        rig.press("Remove");
        assert_eq!(rig.ctx.memory(|m| m.focused()), rig.list);
    }

    #[test]
    fn remove_font_shows_for_a_custom_font_only_and_asks_first() {
        let mut rig = Rig::new();
        rig.cat.kind = FontKind::Bundled;
        rig.focus_list();
        assert!(rig.widget("Remove font").is_none());
        rig.cat.kind = FontKind::Custom;
        rig.frame(Vec::new());
        rig.focus_list();
        rig.click("Remove font");
        assert!(
            rig.cat
                .library
                .user_fonts()
                .any(|n| n == "locus-test-font-722")
        );
        rig.click("Cancel");
        assert!(
            rig.cat
                .library
                .user_fonts()
                .any(|n| n == "locus-test-font-722")
        );
        assert!(rig.widget("Cancel").is_none());
        rig.click("Remove font");
        rig.click("Remove");
        assert!(
            !rig.cat
                .library
                .user_fonts()
                .any(|n| n == "locus-test-font-722")
        );
    }
}
