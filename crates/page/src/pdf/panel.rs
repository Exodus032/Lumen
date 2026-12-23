//! The viewer's own elements: toolbar, sidebar (thumbnails, outline,
//! attached files), menus and dialogs. Chrome's viewer is the model:
//! colours, sizes and wording are measured there.

use lumen_common::dom::{Attribute, Document, ElementData, Namespace, NodeData, NodeId};
use lumen_common::geom::Size;

use super::layout::rotated;
use super::text::{OutlineItem, Overview};

/// The viewer's style sheet (Chrome's PDF viewer colours and metrics:
/// 56 px toolbar `#3c3c3c`, background `#282828`; quiet square controls).
pub(super) const STYLE: &str = "\
html{background:#282828}\
body{margin:0;font:13px 'Segoe UI',system-ui,sans-serif;color:#f1f1f1}\
[hidden]{display:none!important}\
button{margin:0;border:0;padding:0;background:transparent;color:inherit;font:inherit}\
svg{display:block;width:20px;height:20px}\
#toolbar{position:fixed;top:0;left:0;right:0;height:56px;z-index:2;display:flex;align-items:center;\
padding:0 16px;box-sizing:border-box;background:#3c3c3c;user-select:none;cursor:default}\
#start{flex:1 1 0;min-width:0;display:flex;align-items:center;padding-right:20px}\
#title{min-width:0;margin-left:16px;font-weight:600;white-space:nowrap;overflow:hidden;\
text-overflow:ellipsis}\
#center{flex:none;display:flex;align-items:center}\
#end{flex:1 1 0;display:flex;justify-content:flex-end;align-items:center;gap:4px}\
#toolbar input{box-sizing:border-box;height:20px;margin:0;border:0;padding:0 4px;background:#1e1e1e;\
color:#f1f1f1;font:inherit;text-align:center;outline:0}\
#of{margin-left:4px;white-space:nowrap}\
.sep{width:1px;height:20px;margin:0 12px;background:#5f6368}\
#zoom{width:44px;margin:0 4px}\
.icon{display:flex;align-items:center;justify-content:center;flex:none;width:32px;height:32px}\
.icon:hover{background:#4f4f4f}\
.icon:active,.icon.open{background:#5c5c5c}\
.icon:focus-visible,.item:focus-visible,.row:focus-visible,.thumb:focus-visible .pic,\
.action:focus-visible{outline:2px solid #8ab4f8}\
#toolbar[data-fit=page] .to-page,#toolbar[data-fit=width] .to-width{display:none}\
#side{position:fixed;top:56px;left:0;bottom:0;width:300px;z-index:1;display:flex;\
border-right:1px solid #55575a;background:#28292a;user-select:none;cursor:default}\
#tabs{flex:none;width:64px;padding-top:12px;box-sizing:border-box}\
.tab{position:relative;display:flex;align-items:center;justify-content:center;width:64px;height:36px;\
margin-bottom:24px}\
.tab.on{color:#8ab4f8}\
.tab.on::before{content:'';position:absolute;left:0;top:0;width:4px;height:36px;background:#8ab4f8;\
border-radius:0 4px 4px 0}\
.panel{flex:1 1 0;min-width:0;height:100%;box-sizing:border-box;overflow:auto}\
#thumbs{padding-bottom:24px}\
#tabs:not([hidden])~#thumbs{padding-right:28px}\
.thumb{padding-top:24px;text-align:center;line-height:13px}\
.pic{display:block;margin:0 auto 12px;background:#fff;cursor:pointer}\
.thumb.on .pic{outline:6px solid #8ab4f8}\
#outline{padding:20px 20px 20px 0}\
#files{padding:20px 20px 20px 0}\
.item{display:flex;align-items:flex-start;padding:5px 0;line-height:20px;cursor:pointer}\
.item:hover{background:#37383a}\
.item span{min-width:0;overflow:hidden;text-overflow:ellipsis;overflow-wrap:break-word}\
.arrow{flex:none;display:flex;align-items:center;justify-content:center;width:28px;height:20px}\
.arrow svg{width:16px;height:16px}\
.arrow.on svg{transform:rotate(90deg)}\
.file{display:flex;align-items:center;padding:1px 0 1px 28px}\
.file span{flex:1 1 0;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}\
.file .icon{width:28px;height:28px}\
.file svg{width:16px;height:16px}\
#side p{margin:0;padding:5px 28px 15px;line-height:20px;color:#c4c7c5}\
.menu{position:fixed;top:44px;right:16px;z-index:3;min-width:178px;padding:8px 0;box-sizing:border-box;\
border-radius:4px;background:#202124;color:#e3e3e3;box-shadow:0 2px 8px rgba(0,0,0,.5);\
user-select:none;cursor:default}\
.row{display:flex;align-items:center;width:100%;height:36px;padding:0 16px 0 12px;box-sizing:border-box;\
text-align:left;white-space:nowrap}\
.row:hover,.row:focus{background:#37383a;outline:0}\
.row:disabled{opacity:.38;background:transparent}\
.check{flex:none;width:28px}\
.check svg{width:16px;height:16px;visibility:hidden}\
.row.on .check svg{visibility:visible}\
.menu hr{height:1px;margin:8px 0;border:0;background:#3f4042}\
#shade{position:fixed;inset:0;z-index:4;display:flex;align-items:center;justify-content:center;\
background:rgba(0,0,0,.6);cursor:default}\
#dialog{box-sizing:border-box;width:512px;max-width:calc(100% - 32px);max-height:calc(100% - 32px);\
overflow:auto;border-radius:8px;padding:20px 20px 16px;background:#292a2d;color:#e3e3e3;\
box-shadow:0 4px 16px rgba(0,0,0,.5)}\
#dialog.fit{width:auto;min-width:320px}\
#dialog h2{margin:0 0 16px;font-size:15px;font-weight:400;line-height:15px}\
#dialog p{margin:0 0 16px;line-height:20px;color:#c4c7c5}\
#dialog table{border-spacing:0}\
#dialog td{padding:1px 0;line-height:20px;vertical-align:top}\
#dialog td+td{padding-left:12px;min-width:200px;max-width:300px;overflow:hidden;color:#c4c7c5;\
text-overflow:ellipsis;white-space:nowrap}\
#dialog .last td{padding-bottom:8px;border-bottom:1px solid #dadce0}\
#dialog .last+tr td{padding-top:8px}\
#password{box-sizing:border-box;width:100%;height:36px;margin:0;border:0;border-bottom:1px solid #8e918f;\
border-radius:8px 8px 0 0;padding:0 10px;background:#444746;color:#e3e3e3;font:inherit;outline:0}\
#password:focus{border-bottom:2px solid #a8c7fa}\
#password.wrong{border-bottom:2px solid #f2b8b5}\
#wrong{height:16px;padding:4px 10px 0;font-size:11px;line-height:16px;color:#f2b8b5}\
.actions{display:flex;justify-content:flex-end;margin:16px -4px 0 0}\
.action{height:36px;padding:0 16px;border-radius:18px;background:#a8c7fa;color:#062e6f;font-weight:500}\
.action:hover{background:#9cbbf0}\
.action:focus-visible{outline-offset:2px}\
#pages{position:relative}\
.page{position:absolute;display:block;background:#fff;box-shadow:0 2px 6px rgba(0,0,0,.5)}\
.field{position:absolute;box-sizing:border-box;margin:0;border:0;padding:0;border-radius:0;appearance:none;\
background:transparent;color:transparent;outline:0;resize:none;font-family:Arial,sans-serif}\
.field.box:focus-visible{outline:2px solid #1a73e8}\
.field.typed{opacity:0}\
.field.typed:focus{opacity:1;background:#fff}\
.field.typed[data-turned]:focus{left:var(--left)!important;top:var(--top)!important;\
width:var(--width)!important;height:var(--height)!important;z-index:1;outline:1px solid #1a73e8}\
[data-present] #toolbar,[data-present] #side,[data-present] .menu{display:none}\
[data-locked] #center,[data-locked] #end{visibility:hidden}";

/// Toolbar icons: 24-unit outline paths drawn at 20 px.
const ICON_MENU: &str = "M4 7h16M4 12h16M4 17h16";
const ICON_ZOOM_OUT: &str = "M5 12h14";
const ICON_ZOOM_IN: &str = "M12 5v14M5 12h14";
/// Fit to page: a page with arrows to its top and bottom.
const ICON_FIT_PAGE: &str = "M6 3h12v18H6zM9.5 9 12 6.5 14.5 9M9.5 15l2.5 2.5 2.5-2.5";
/// Fit to width: a page with arrows to its sides.
const ICON_FIT_WIDTH: &str = "M3 6h18v12H3zM9 9.5 6.5 12 9 14.5M15 9.5l2.5 2.5-2.5 2.5";
const ICON_ROTATE: &str = "M5 10a7.5 7.5 0 1 1 1.6 6.8M5 4.5V10h5.5";
const ICON_DOWNLOAD: &str = "M12 4v11M7 10l5 5 5-5M5 20h14";
const ICON_PRINT: &str = "M7 9V4h10v5M7 17H4v-8h16v8h-3M7 14h10v6H7z";
const ICON_MORE: &str = "M12 4.9v2.2M12 10.9v2.2M12 16.9v2.2";
const ICON_THUMBNAILS: &str = "M4 4h16v16H4zM7 16.5l3.5-4.5 2.5 3 1.5-2 2.5 3.5z";
const ICON_OUTLINE: &str = "M4 4h16v16H4zM7.5 8.5h1M11 8.5h6M7.5 12h1M11 12h6M7.5 15.5h1M11 15.5h6";
const ICON_FILES: &str = "M17 7v9.5a4.5 4.5 0 0 1-9 0V6.5a3 3 0 0 1 6 0V16a1.5 1.5 0 0 1-3 0V7.5";
const ICON_ARROW: &str = "M9 6l6 6-6 6";
const ICON_CHECK: &str = "M5 12.5l4.5 4.5L19 7.5";

/// Widths of upright and lying thumbnails.
const UPRIGHT: f32 = 108.0;
const LYING: f32 = 140.0;

/// A detached element in `ns` with `attrs`.
fn element(doc: &mut Document, ns: Namespace, name: &str, attrs: &[(&str, &str)]) -> NodeId {
    let mut data = ElementData::new(
        name,
        attrs.iter().map(|(k, v)| Attribute::new(*k, *v)).collect(),
    );
    data.namespace = ns;
    doc.create_node(NodeData::Element(data))
}

pub(super) fn add(
    doc: &mut Document,
    parent: NodeId,
    name: &str,
    attrs: &[(&str, &str)],
) -> NodeId {
    let el = element(doc, Namespace::Html, name, attrs);
    doc.append_child(parent, el);
    el
}

fn add_text(
    doc: &mut Document,
    parent: NodeId,
    name: &str,
    attrs: &[(&str, &str)],
    text: &str,
) -> NodeId {
    let el = add(doc, parent, name, attrs);
    doc.append_text(el, text);
    el
}

fn icon(doc: &mut Document, parent: NodeId, path: &str, class: &str) {
    let svg = element(
        doc,
        Namespace::Svg,
        "svg",
        &[
            ("viewBox", "0 0 24 24"),
            ("class", class),
            ("fill", "none"),
            ("stroke", "currentColor"),
            ("stroke-width", "1.75"),
        ],
    );
    doc.append_child(parent, svg);
    let p = element(doc, Namespace::Svg, "path", &[("d", path)]);
    doc.append_child(svg, p);
}

/// A button running viewer action `action` ([`super::Action`]), with
/// `icons` (path data, optional class each).
fn button(
    doc: &mut Document,
    parent: NodeId,
    action: &str,
    label: &str,
    icons: &[(&str, &str)],
) -> NodeId {
    let b = add(
        doc,
        parent,
        "button",
        &[
            ("class", "icon"),
            ("data-pdf", action),
            ("title", label),
            ("aria-label", label),
        ],
    );
    for &(path, class) in icons {
        icon(doc, b, path, class);
    }
    b
}

pub(super) fn set_class(doc: &mut Document, el: NodeId, class: &str, on: bool) {
    let old = doc.element(el).and_then(|e| e.attr("class")).unwrap_or("");
    let mut classes: Vec<&str> = old.split_whitespace().filter(|c| *c != class).collect();
    if on {
        classes.push(class);
    }
    let new = classes.join(" ");
    if new != old {
        doc.set_attribute(el, "class", new);
    }
}

pub(super) fn set_hidden(doc: &mut Document, el: NodeId, hidden: bool) {
    if hidden {
        doc.set_attribute(el, "hidden", "");
    } else {
        doc.remove_attribute(el, "hidden");
    }
}

/// A sidebar panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    Thumbnails,
    Outline,
    Files,
}

/// The viewer's elements that change.
pub(super) struct Panel {
    pub body: NodeId,
    pub toolbar: NodeId,
    /// The title's text in the toolbar and in the head.
    pub titles: [NodeId; 2],
    pub page_input: NodeId,
    pub of: NodeId,
    pub zoom_input: NodeId,
    pub fit_button: NodeId,
    pub side: NodeId,
    tabs: NodeId,
    /// The tab buttons and the panels, by [`Tab`].
    tab_buttons: [NodeId; 3],
    panels: [NodeId; 3],
    pub tab: Tab,
    /// The thumbnails' images and boxes by page; made when first shown.
    pub thumbnails: Vec<(NodeId, NodeId)>,
    /// The outline's rows made so far, by item, and whether they are open.
    rows: Vec<Option<(NodeId, bool)>>,
    pub menu: NodeId,
    pub spreads_row: NodeId,
    pub annotations_row: NodeId,
    more: NodeId,
    /// "With your changes" / "Without your changes".
    pub save_menu: NodeId,
    pub shade: Option<NodeId>,
    pub password: Option<NodeId>,
    wrong: Option<NodeId>,
    pub container: NodeId,
}

impl Panel {
    /// The elements for a document called `title`. `framed`: shown in a
    /// frame (which neither prints nor presents).
    pub fn new(doc: &mut Document, title: &str, framed: bool) -> Panel {
        let html = add(doc, NodeId::ROOT, "html", &[("lang", "en")]);
        let head = add(doc, html, "head", &[]);
        let t = add(doc, head, "title", &[]);
        let head_title = doc.append_text(t, title);
        let style = add(doc, head, "style", &[]);
        doc.append_text(style, STYLE);
        let body = add(doc, html, "body", &[]);

        let toolbar = add(doc, body, "div", &[("id", "toolbar")]);
        let start = add(doc, toolbar, "div", &[("id", "start")]);
        button(doc, start, "sidebar", "Menu", &[(ICON_MENU, "")]);
        let name = add(doc, start, "div", &[("id", "title")]);
        let bar_title = doc.append_text(name, title);
        let center = add(doc, toolbar, "div", &[("id", "center")]);
        let page_input = add(
            doc,
            center,
            "input",
            &[
                ("id", "page"),
                ("value", "1"),
                ("aria-label", "Page number"),
            ],
        );
        let of = add(doc, center, "span", &[("id", "of")]);
        let of = doc.append_text(of, "/ 1");
        add(doc, center, "div", &[("class", "sep")]);
        button(doc, center, "zoom-out", "Zoom out", &[(ICON_ZOOM_OUT, "")]);
        let zoom_input = add(
            doc,
            center,
            "input",
            &[
                ("id", "zoom"),
                ("value", "100%"),
                ("aria-label", "Zoom level"),
            ],
        );
        button(doc, center, "zoom-in", "Zoom in", &[(ICON_ZOOM_IN, "")]);
        add(doc, center, "div", &[("class", "sep")]);
        let fit_button = button(
            doc,
            center,
            "fit",
            "Fit to page",
            &[(ICON_FIT_PAGE, "to-page"), (ICON_FIT_WIDTH, "to-width")],
        );
        let label = "Rotate counterclockwise";
        button(doc, center, "rotate", label, &[(ICON_ROTATE, "")]);
        let end = add(doc, toolbar, "div", &[("id", "end")]);
        button(doc, end, "download", "Download", &[(ICON_DOWNLOAD, "")]);
        if !framed {
            button(doc, end, "print", "Print", &[(ICON_PRINT, "")]);
        }
        let more = button(doc, end, "more", "More actions", &[(ICON_MORE, "")]);

        let side = add(doc, body, "div", &[("id", "side")]);
        let tabs = add(doc, side, "div", &[("id", "tabs"), ("hidden", "")]);
        let tab_buttons = [
            ("tab:0", "Thumbnails", ICON_THUMBNAILS),
            ("tab:1", "Document outline", ICON_OUTLINE),
            ("tab:2", "Attachments", ICON_FILES),
        ]
        .map(|(action, label, path)| {
            let holder = add(doc, tabs, "div", &[("class", "tab")]);
            button(doc, holder, action, label, &[(path, "")]);
            holder
        });
        let panels = ["thumbs", "outline", "files"]
            .map(|id| add(doc, side, "div", &[("id", id), ("class", "panel")]));

        let menu = add(doc, body, "div", &[("class", "menu"), ("hidden", "")]);
        let row = |doc: &mut Document, menu, action, text| -> NodeId {
            let row = add(
                doc,
                menu,
                "button",
                &[("class", "row"), ("data-pdf", action)],
            );
            let check = add(doc, row, "span", &[("class", "check")]);
            icon(doc, check, ICON_CHECK, "");
            doc.append_text(row, text);
            row
        };
        let spreads_row = row(doc, menu, "spreads", "Two page view");
        let annotations_row = row(doc, menu, "annotations", "Annotations");
        set_class(doc, annotations_row, "on", true);
        add(doc, menu, "hr", &[]);
        let present = row(doc, menu, "present", "Present");
        if framed {
            doc.set_attribute(present, "disabled", "");
        }
        row(doc, menu, "properties", "Document properties");
        let save_menu = add(doc, body, "div", &[("class", "menu"), ("hidden", "")]);
        row(doc, save_menu, "save-changed", "With your changes");
        row(doc, save_menu, "save-original", "Without your changes");

        let container = add(doc, body, "div", &[("id", "pages")]);
        let mut panel = Panel {
            body,
            toolbar,
            titles: [bar_title, head_title],
            page_input,
            of,
            zoom_input,
            fit_button,
            side,
            tabs,
            tab_buttons,
            panels,
            tab: Tab::Thumbnails,
            thumbnails: Vec::new(),
            rows: Vec::new(),
            menu,
            spreads_row,
            annotations_row,
            more,
            save_menu,
            shade: None,
            password: None,
            wrong: None,
            container,
        };
        panel.choose(doc, Tab::Thumbnails);
        panel
    }

    /// The document has `pages` pages.
    pub fn set_page_count(&self, doc: &mut Document, pages: usize) {
        let digits = pages.to_string().len();
        let width = format!("width:{}px", 16 + 8 * digits);
        doc.set_attribute(self.page_input, "style", width);
        doc.set_text(self.of, format!("/ {pages}"));
    }

    /// Whether `el` (or an ancestor) is one of the viewer's own parts, not
    /// the area with the pages.
    pub fn holds(&self, doc: &Document, el: NodeId) -> bool {
        let own = [self.toolbar, self.side, self.menu, self.save_menu];
        std::iter::once(el)
            .chain(doc.ancestors(el))
            .any(|n| own.contains(&n) || self.shade == Some(n))
    }

    // --- sidebar -----------------------------------------------------------------

    /// Show `tab`.
    pub fn choose(&mut self, doc: &mut Document, tab: Tab) {
        self.tab = tab;
        for i in 0..3 {
            let on = i == tab as usize;
            set_class(doc, self.tab_buttons[i], "on", on);
            set_hidden(doc, self.panels[i], !on);
        }
    }

    /// Thumbnails for pages of `sizes`: their boxes; the caller gives them
    /// their images.
    pub fn add_thumbnails(&mut self, doc: &mut Document, sizes: &[Size], rotation: u16) {
        for (i, &size) in sizes.iter().enumerate() {
            let number = (i + 1).to_string();
            let holder = add(
                doc,
                self.panels[Tab::Thumbnails as usize],
                "div",
                &[("class", "thumb"), ("data-pdf", &format!("page:{i}"))],
            );
            let (w, h) = thumbnail_size(size, rotation);
            let image = add(
                doc,
                holder,
                "img",
                &[
                    ("class", "pic"),
                    ("alt", &format!("Thumbnail for page {number}")),
                    ("draggable", "false"),
                    ("style", &format!("width:{w}px;height:{h}px")),
                ],
            );
            doc.append_text(holder, &number);
            self.thumbnails.push((image, holder));
        }
    }

    pub fn resize_thumbnails(&self, doc: &mut Document, sizes: &[Size], rotation: u16) {
        for (&(image, _), &size) in self.thumbnails.iter().zip(sizes) {
            let (w, h) = thumbnail_size(size, rotation);
            doc.set_attribute(image, "style", format!("width:{w}px;height:{h}px"));
        }
    }

    /// Fill the outline and the attached files; the tabs show when there
    /// is a choice.
    pub fn fill(&mut self, doc: &mut Document, overview: &Overview) {
        let (outline, files) = (&overview.outline, &overview.files);
        self.rows = vec![None; outline.len()];
        let top = (0..outline.len()).filter(|&i| outline[i].depth == 0);
        for i in top {
            self.add_row(doc, outline, i, None);
        }
        for (i, name) in files.iter().enumerate() {
            let panel = self.panels[Tab::Files as usize];
            let row = add(doc, panel, "div", &[("class", "file")]);
            add_text(doc, row, "span", &[("title", name)], name);
            let label = "Download the attachment";
            button(
                doc,
                row,
                &format!("file:{i}"),
                label,
                &[(ICON_DOWNLOAD, "")],
            );
        }
        set_hidden(doc, self.tab_buttons[1], outline.is_empty());
        set_hidden(doc, self.tab_buttons[2], files.is_empty());
        set_hidden(doc, self.tabs, outline.is_empty() && files.is_empty());
    }

    /// Item `index` of the outline, before row `before` or last.
    fn add_row(
        &mut self,
        doc: &mut Document,
        outline: &[OutlineItem],
        index: usize,
        before: Option<NodeId>,
    ) {
        let item = &outline[index];
        let row = element(
            doc,
            Namespace::Html,
            "div",
            &[
                ("class", "item"),
                ("tabindex", "0"),
                ("data-pdf", &format!("item:{index}")),
                ("style", &format!("padding-left:{}px", 20 * item.depth)),
            ],
        );
        let panel = self.panels[Tab::Outline as usize];
        match before {
            Some(b) => doc.insert_before(panel, row, b),
            None => doc.append_child(panel, row),
        }
        let has_children = outline.get(index + 1).is_some_and(|n| n.depth > item.depth);
        if has_children {
            let arrow = add(
                doc,
                row,
                "button",
                &[
                    ("class", "arrow"),
                    ("data-pdf", &format!("open:{index}")),
                    ("aria-label", "Section"),
                    ("aria-expanded", "false"),
                ],
            );
            icon(doc, arrow, ICON_ARROW, "");
        } else {
            add(doc, row, "div", &[("class", "arrow")]);
        }
        add_text(doc, row, "span", &[], &item.title);
        self.rows[index] = Some((row, false));
    }

    /// Open or close item `index` of the outline.
    pub fn toggle_row(&mut self, doc: &mut Document, outline: &[OutlineItem], index: usize) {
        let Some(&Some((row, open))) = self.rows.get(index) else {
            return;
        };
        self.rows[index] = Some((row, !open));
        let arrow = doc.children(row).next();
        if let Some(arrow) = arrow {
            set_class(doc, arrow, "on", !open);
            doc.set_attribute(arrow, "aria-expanded", (!open).to_string());
        }
        let depth = outline[index].depth;
        let end = (index + 1..outline.len())
            .find(|&i| outline[i].depth <= depth)
            .unwrap_or(outline.len());
        if open {
            for i in index + 1..end {
                if let Some((row, _)) = self.rows[i].take() {
                    doc.detach(row);
                }
            }
        } else {
            let next = self.rows[end..].iter().flatten().next().map(|r| r.0);
            for i in index + 1..end {
                if outline[i].depth == depth + 1 {
                    self.add_row(doc, outline, i, next);
                }
            }
        }
    }

    // --- menus and dialogs -------------------------------------------------------

    pub fn menu_open(&self, doc: &Document) -> bool {
        [self.menu, self.save_menu]
            .iter()
            .any(|&m| doc.element(m).is_some_and(|e| !e.has_attr("hidden")))
    }

    /// Open `menu`, or close both.
    pub fn show_menu(&self, doc: &mut Document, menu: Option<NodeId>) {
        for m in [self.menu, self.save_menu] {
            set_hidden(doc, m, menu != Some(m));
        }
        set_class(doc, self.more, "open", menu == Some(self.menu));
    }

    pub fn close_dialog(&mut self, doc: &mut Document) {
        if let Some(shade) = self.shade.take() {
            doc.detach(shade);
        }
        (self.password, self.wrong) = (None, None);
    }

    fn dialog(&mut self, doc: &mut Document, class: &str, title: &str) -> NodeId {
        self.close_dialog(doc);
        let shade = add(doc, self.body, "div", &[("id", "shade")]);
        self.shade = Some(shade);
        let dialog = add(
            doc,
            shade,
            "div",
            &[
                ("id", "dialog"),
                ("class", class),
                ("role", "dialog"),
                ("aria-label", title),
            ],
        );
        add_text(doc, dialog, "h2", &[], title);
        dialog
    }

    fn action(doc: &mut Document, dialog: NodeId, action: &str, label: &str) -> NodeId {
        let actions = add(doc, dialog, "div", &[("class", "actions")]);
        let attrs = [("class", "action"), ("data-pdf", action)];
        add_text(doc, actions, "button", &attrs, label)
    }

    /// Ask for the password; the field.
    pub fn ask_password(&mut self, doc: &mut Document) -> NodeId {
        let dialog = self.dialog(doc, "", "Password required");
        let message = "This document is password protected. Please enter a password.";
        add_text(doc, dialog, "p", &[], message);
        let field = add(
            doc,
            dialog,
            "input",
            &[
                ("id", "password"),
                ("type", "password"),
                ("autocomplete", "off"),
                ("aria-label", "Password"),
            ],
        );
        let wrong = add(doc, dialog, "div", &[("id", "wrong"), ("role", "alert")]);
        Panel::action(doc, dialog, "unlock", "Submit");
        (self.password, self.wrong) = (Some(field), Some(wrong));
        field
    }

    pub fn password_was_wrong(&self, doc: &mut Document) {
        if let (Some(field), Some(wrong)) = (self.password, self.wrong) {
            set_class(doc, field, "wrong", true);
            doc.remove_children(wrong);
            doc.append_text(wrong, "Incorrect password");
        }
    }

    /// The document properties; the button that closes them.
    pub fn show_properties(&mut self, doc: &mut Document, facts: &Facts) -> NodeId {
        let dialog = self.dialog(doc, "fit", "Document properties");
        let table = add(doc, dialog, "table", &[]);
        let table = add(doc, table, "tbody", &[]);
        let o = facts.overview;
        let size = file_size(facts.bytes);
        let pages = facts.sizes.len().to_string();
        let page_size = page_size(facts.sizes);
        let rows: [(&str, &str, bool); 14] = [
            ("File name:", facts.filename, false),
            ("File size:", &size, true),
            ("Title:", &o.title, false),
            ("Author:", &o.author, false),
            ("Subject:", &o.subject, false),
            ("Keywords:", &o.keywords, false),
            ("Created:", &o.created, false),
            ("Modified:", &o.modified, false),
            ("Application:", &o.creator, true),
            ("PDF producer:", &o.producer, false),
            ("PDF version:", &o.version, false),
            ("Page count:", &pages, false),
            ("Page size:", &page_size, true),
            (
                "Fast web view:",
                if o.linearized { "Yes" } else { "No" },
                false,
            ),
        ];
        for (name, value, last) in rows {
            let class = if last { "last" } else { "" };
            let row = add(doc, table, "tr", &[("class", class)]);
            add_text(doc, row, "td", &[], name);
            let value = if value.is_empty() { "-" } else { value };
            add_text(doc, row, "td", &[("title", value)], value);
        }
        Panel::action(doc, dialog, "close", "Close")
    }
}

/// What the properties say besides the [`Overview`].
pub(super) struct Facts<'a> {
    pub overview: &'a Overview,
    pub filename: &'a str,
    pub bytes: usize,
    pub sizes: &'a [Size],
}

/// A thumbnail's size in CSS px (Chrome's: 108 px wide, 140 when lying).
pub(super) fn thumbnail_size(size: Size, rotation: u16) -> (f32, f32) {
    let s = rotated(size, rotation);
    if s.width <= 0.0 || s.height <= 0.0 {
        return (UPRIGHT, LYING);
    }
    let width = if s.width < s.height { UPRIGHT } else { LYING };
    let height = (s.height * width / s.width).round();
    (width, height.clamp(1.0, 4.0 * LYING))
}

fn file_size(bytes: usize) -> String {
    let mut value = bytes as f64;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    for unit in ["KB", "MB"] {
        value /= 1024.0;
        if value < 1024.0 {
            return format!("{value:.1} {unit}");
        }
    }
    format!("{:.1} GB", value / 1024.0)
}

/// The pages' size in inches, as Chrome puts it.
fn page_size(sizes: &[Size]) -> String {
    let Some(first) = sizes.first() else {
        return String::new();
    };
    let same =
        |s: &Size| (s.width - first.width).abs() < 0.5 && (s.height - first.height).abs() < 0.5;
    if !sizes.iter().all(same) {
        return "Varies".to_owned();
    }
    let (w, h) = (first.width / 96.0, first.height / 96.0);
    let way = if h > w { "portrait" } else { "landscape" };
    format!("{w:.2} \u{D7} {h:.2} in ({way})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_read_like_chromes() {
        assert_eq!(file_size(432), "432 B");
        assert_eq!(file_size(35_311), "34.5 KB");
        assert_eq!(file_size(2_215_244), "2.1 MB");
        let letter = Size::new(816.0, 1056.0);
        assert_eq!(page_size(&[letter]), "8.50 \u{D7} 11.00 in (portrait)");
        assert_eq!(page_size(&[letter, rotated(letter, 90)]), "Varies");
    }

    #[test]
    fn thumbnails_have_chromes_sizes() {
        let letter = Size::new(816.0, 1056.0);
        assert_eq!(thumbnail_size(letter, 0), (108.0, 140.0));
        assert_eq!(thumbnail_size(letter, 90), (140.0, 108.0));
        assert_eq!(thumbnail_size(Size::new(1122.67, 793.33), 0), (140.0, 99.0));
        assert_eq!(thumbnail_size(Size::ZERO, 0), (108.0, 140.0));
        assert_eq!(thumbnail_size(Size::new(1.0, 1e6), 0).1, 560.0);
    }

    #[test]
    fn outline_rows_open_and_close() {
        let item = |title: &str, depth| OutlineItem {
            title: title.to_owned(),
            depth,
            target: None,
        };
        let overview = Overview {
            outline: vec![
                item("A", 0),
                item("A1", 1),
                item("A1a", 2),
                item("A2", 1),
                item("B", 0),
            ],
            ..Default::default()
        };
        let mut doc = Document::new(lumen_common::Url::parse("https://example.com/").unwrap());
        let mut panel = Panel::new(&mut doc, "x", false);
        panel.fill(&mut doc, &overview);
        let titles = |doc: &Document, panel: &Panel| -> Vec<String> {
            doc.children(panel.panels[1])
                .map(|r| doc.text_content(r))
                .collect()
        };
        assert_eq!(titles(&doc, &panel), ["A", "B"]);
        panel.toggle_row(&mut doc, &overview.outline, 0);
        assert_eq!(titles(&doc, &panel), ["A", "A1", "A2", "B"]);
        panel.toggle_row(&mut doc, &overview.outline, 1);
        assert_eq!(titles(&doc, &panel), ["A", "A1", "A1a", "A2", "B"]);
        // Closing takes everything below along.
        panel.toggle_row(&mut doc, &overview.outline, 0);
        assert_eq!(titles(&doc, &panel), ["A", "B"]);
        panel.toggle_row(&mut doc, &overview.outline, 0);
        assert_eq!(titles(&doc, &panel), ["A", "A1", "A2", "B"]);
    }
}
