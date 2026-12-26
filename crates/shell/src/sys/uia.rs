//! Windows UI Automation: screen readers and other assistive technology read
//! the window's tree ([`crate::a11y`]) through the providers here.
//!
//! Nothing of it runs (nor is its library loaded) before a client asks the
//! window for its object. Clients call the providers on threads of their own:
//! these only read the snapshot of [`show`]; what a client does goes to the
//! window's thread as a message.

// (The names of the system.)
#![allow(non_upper_case_globals)]

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use lumen_common::a11y::{Action, Landmark, Node, Role, States, Tree, Unit};
use lumen_common::geom::{Point, Rect};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayGetElement,
    SafeArrayPutElement, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{VARENUM, VARIANT, VT_I4, VT_R8, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::*;
use windows::core::{
    BOOL, BSTR, ComObject, Error, HRESULT, IUnknown, Interface, PCSTR, PCWSTR, Ref, Result,
    implement_decl, s, w,
};

use crate::a11y::{Shown, WINDOW};

/// What a client did with a node; `None`: one asked for the first time.
pub type Asked = Option<(u64, Action)>;

struct Window {
    hwnd: isize,
    shown: Mutex<Arc<Shown>>,
    /// A client asked for the tree.
    known: Mutex<bool>,
    tell: Box<dyn Fn(Asked) + Send + Sync>,
}

fn windows() -> MutexGuard<'static, HashMap<isize, Arc<Window>>> {
    static ALL: OnceLock<Mutex<HashMap<isize, Arc<Window>>>> = OnceLock::new();
    let all = ALL.get_or_init(Mutex::default);
    all.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Window `hwnd` answers clients from now on; `tell` hears what they do.
pub fn install(hwnd: isize, tell: Box<dyn Fn(Asked) + Send + Sync>) {
    let window = Window {
        hwnd,
        shown: Mutex::default(),
        known: Mutex::new(false),
        tell,
    };
    windows().insert(hwnd, Arc::new(window));
}

/// The window goes away.
pub fn remove(hwnd: isize) {
    let window = windows().remove(&hwnd);
    if let Some(window) = window
        && *window.known()
        && let Some(api) = api()
    {
        // SAFETY: the documented way to say that the window's providers are
        // gone; no pointer is passed.
        unsafe {
            (api.answer)(
                HWND(hwnd as *mut c_void),
                WPARAM(0),
                LPARAM(0),
                std::ptr::null_mut(),
            )
        };
    }
}

/// The answer to `WM_GETOBJECT`, if it is for UI Automation.
pub fn answer(hwnd: isize, wparam: usize, lparam: isize) -> Option<isize> {
    // (Only the lower half counts.)
    if lparam as i32 != UiaRootObjectId {
        return None;
    }
    let window = windows().get(&hwnd).cloned()?;
    let api = api()?;
    if !std::mem::replace(&mut *window.known(), true) {
        (window.tell)(None);
    }
    let root = simple(&window, WINDOW);
    // SAFETY: the message's own parameters; the provider outlives the call,
    // which takes a reference of its own.
    let answer = unsafe {
        (api.answer)(
            HWND(hwnd as *mut c_void),
            WPARAM(wparam),
            LPARAM(lparam),
            root.as_raw(),
        )
    };
    Some(answer.0)
}

/// What window `hwnd` showed last.
pub fn shown(hwnd: isize) -> Arc<Shown> {
    let window = windows().get(&hwnd).cloned();
    window.map_or_else(Arc::default, |w| w.shown())
}

/// Window `hwnd` shows `now`; clients hear what changed.
pub fn show(hwnd: isize, now: Shown) {
    let Some(window) = windows().get(&hwnd).cloned() else {
        return;
    };
    let now = Arc::new(now);
    let before = {
        let mut shown = window.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if **shown == *now {
            return;
        }
        std::mem::replace(&mut *shown, Arc::clone(&now))
    };
    window.report(&before, &now);
}

/// The functions of UIAutomationCore.dll used here, loaded when a client
/// asks: hardly any window is ever asked.
struct Api {
    answer: unsafe extern "system" fn(HWND, WPARAM, LPARAM, *mut c_void) -> LRESULT,
    host: unsafe extern "system" fn(HWND, *mut *mut c_void) -> HRESULT,
    raise: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    structure: unsafe extern "system" fn(*mut c_void, i32, *mut i32, i32) -> HRESULT,
    changed: unsafe extern "system" fn(*mut c_void, i32, VARIANT, VARIANT) -> HRESULT,
    unsupported: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    let load = || {
        let name = w!("uiautomationcore.dll");
        // SAFETY: a system library, from the system's folder only; it is
        // never unloaded, so its functions stay valid. Each is cast to its
        // documented signature.
        unsafe {
            let dll = LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let find = |dll: HMODULE, name: PCSTR| GetProcAddress(dll, name);
            Some(Api {
                answer: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(HWND, WPARAM, LPARAM, *mut c_void) -> LRESULT,
                >(find(dll, s!("UiaReturnRawElementProvider"))?),
                host: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(HWND, *mut *mut c_void) -> HRESULT,
                >(find(dll, s!("UiaHostProviderFromHwnd"))?),
                raise: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
                >(find(dll, s!("UiaRaiseAutomationEvent"))?),
                structure: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(*mut c_void, i32, *mut i32, i32) -> HRESULT,
                >(find(dll, s!("UiaRaiseStructureChangedEvent"))?),
                changed: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(*mut c_void, i32, VARIANT, VARIANT) -> HRESULT,
                >(find(
                    dll,
                    s!("UiaRaiseAutomationPropertyChangedEvent"),
                )?),
                unsupported: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
                >(find(dll, s!("UiaGetReservedNotSupportedValue"))?),
            })
        }
    };
    API.get_or_init(load).as_ref()
}

/// Changes told one by one; beyond that a client reads the page again.
const MAX_CHANGES: usize = 40;

impl Window {
    fn known(&self) -> MutexGuard<'_, bool> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn shown(&self) -> Arc<Shown> {
        let shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&shown)
    }

    /// `rect` (physical px of the window) on the screen.
    fn on_screen(&self, rect: Rect) -> UiaRect {
        let mut at = POINT::default();
        // SAFETY: a plain query into a live local; a window that is gone
        // leaves it as it is.
        let _ = unsafe { ClientToScreen(HWND(self.hwnd as *mut c_void), &mut at) };
        UiaRect {
            left: f64::from(rect.x) + f64::from(at.x),
            top: f64::from(rect.y) + f64::from(at.y),
            width: f64::from(rect.width),
            height: f64::from(rect.height),
        }
    }

    /// A point of the screen in physical px of the window.
    fn in_window(&self, x: f64, y: f64) -> Point {
        let mut at = POINT {
            x: x as i32,
            y: y as i32,
        };
        // SAFETY: as in `on_screen`.
        let _ = unsafe { ScreenToClient(HWND(self.hwnd as *mut c_void), &mut at) };
        Point::new(at.x as f32, at.y as f32)
    }

    fn report(self: &Arc<Window>, before: &Shown, now: &Shown) {
        let Some(api) = api() else { return };
        let raise = |id: u64, event: UIA_EVENT_ID| {
            // SAFETY: the provider outlives the call.
            let _ = unsafe { (api.raise)(simple(self, id).as_raw(), event.0) };
        };
        let changed = |id: u64, property: UIA_PROPERTY_ID, old: VARIANT, new: VARIANT| {
            let what = simple(self, id);
            // SAFETY: as above; the callee frees neither value ("by value"
            // on x64 is a pointer to them), so both are dropped here.
            unsafe {
                let old = std::mem::ManuallyDrop::new(old);
                let new = std::mem::ManuallyDrop::new(new);
                let _ = (api.changed)(
                    what.as_raw(),
                    property.0,
                    std::ptr::read(&*old),
                    std::ptr::read(&*new),
                );
                drop(std::mem::ManuallyDrop::into_inner(old));
                drop(std::mem::ManuallyDrop::into_inner(new));
            }
        };
        let restructured = |id: u64| {
            let mut runtime = runtime_id(id);
            let len = runtime.len() as i32;
            // SAFETY: the ids live until the call returns.
            let _ = unsafe {
                (api.structure)(
                    simple(self, id).as_raw(),
                    StructureChangeType_ChildrenInvalidated.0,
                    runtime.as_mut_ptr(),
                    len,
                )
            };
        };
        let ids = |tree: &Tree| tree.nodes.iter().map(|n| n.id).collect::<Vec<u64>>();
        let mut fresh: HashSet<u64> = HashSet::new();
        let mut live = Vec::new();
        for (old, new, root) in [
            (Some(&before.shell), Some(&now.shell), WINDOW),
            (
                before.page.as_ref(),
                now.page.as_ref(),
                now.page.as_ref().map_or(WINDOW, |p| p.nodes[0].id),
            ),
        ] {
            let (Some(old), Some(new)) = (old, new) else {
                if new.is_some() || old.is_some() {
                    restructured(root);
                }
                continue;
            };
            if Arc::ptr_eq(old, new) {
                continue;
            }
            if ids(old) != ids(new) {
                restructured(root);
            }
            let mut told = 0;
            for node in &new.nodes {
                let was = old.get(node.id);
                if was.is_none() {
                    fresh.insert(node.id);
                }
                let said = &new.text[node.text.clone()];
                let had = was.map(|w| &old.text[w.text.clone()]);
                if node.states.has(States::LIVE) && !said.is_empty() && had != Some(said) {
                    live.push(node.id);
                }
                let Some(was) = was.filter(|_| told < MAX_CHANGES) else {
                    continue;
                };
                let told_before = told;
                if was.name != node.name && node.role != Role::Text {
                    let (a, b) = (was.name.as_str(), node.name.as_str());
                    changed(node.id, UIA_NamePropertyId, a.into(), b.into());
                    told += 1;
                }
                if was.value != node.value && node.value.is_some() {
                    let a = was.value.as_deref().unwrap_or_default();
                    let b = node.value.as_deref().unwrap_or_default();
                    changed(node.id, UIA_ValueValuePropertyId, a.into(), b.into());
                    if node.role == Role::Edit {
                        raise(node.id, UIA_Text_TextChangedEventId);
                    }
                    told += 1;
                }
                if was.states != node.states {
                    let flag = |n: &Node, s| n.states.has(s);
                    if flag(node, States::TOGGLES) && toggled(was) != toggled(node) {
                        let (a, b) = (toggled(was).0, toggled(node).0);
                        let property = UIA_ToggleToggleStatePropertyId;
                        changed(node.id, property, a.into(), b.into());
                    }
                    if flag(node, States::EXPANDS) && expanded(was) != expanded(node) {
                        let (a, b) = (expanded(was).0, expanded(node).0);
                        let property = UIA_ExpandCollapseExpandCollapseStatePropertyId;
                        changed(node.id, property, a.into(), b.into());
                    }
                    if flag(node, States::SELECTED) && !flag(was, States::SELECTED) {
                        raise(node.id, UIA_SelectionItem_ElementSelectedEventId);
                    }
                    let (a, b) = (flag(was, States::DISABLED), flag(node, States::DISABLED));
                    if a != b {
                        let property = UIA_IsEnabledPropertyId;
                        changed(node.id, property, (!a).into(), (!b).into());
                    }
                    told += 1;
                }
                if was.meter != node.meter
                    && let (Some(a), Some(b)) = (was.meter, node.meter)
                {
                    let property = UIA_RangeValueValuePropertyId;
                    changed(node.id, property, a.now.into(), b.now.into());
                    told += 1;
                }
                debug_assert!(told >= told_before);
            }
        }
        let focus = now.focus();
        if now.active && (focus != before.focus() || !before.active || fresh.contains(&focus)) {
            raise(focus, UIA_AutomationFocusChangedEventId);
        }
        let selection = |s: &Shown| s.find(s.focus()).and_then(|(t, _)| t.selection.clone());
        let selected = selection(now);
        if now.active && selected.is_some() && selection(before) != selected {
            raise(focus, UIA_Text_TextSelectionChangedEventId);
        }
        for id in live {
            raise(id, UIA_LiveRegionChangedEventId);
        }
    }
}

fn runtime_id(id: u64) -> [i32; 3] {
    [UiaAppendRuntimeId as i32, (id >> 32) as i32, id as i32]
}

fn gone() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

/// "There is none": success without an object.
fn none() -> Error {
    Error::empty()
}

fn invalid() -> Error {
    Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32))
}

/// A one-dimensional array of `items` of type `vt`, whose elements `at`
/// gives as pointers to what `SafeArrayPutElement` takes.
fn array<T>(vt: VARENUM, items: &[T], at: impl Fn(&T) -> *const c_void) -> Result<*mut SAFEARRAY> {
    // SAFETY: a new array of the length filled below, element by element of
    // the type it was made for (interfaces are referenced by the callee);
    // the receiver destroys it.
    unsafe {
        let made = SafeArrayCreateVector(vt, 0, items.len() as u32);
        if made.is_null() {
            return Err(Error::from_thread());
        }
        for (i, item) in items.iter().enumerate() {
            if let Err(e) = SafeArrayPutElement(made, &(i as i32), at(item)) {
                let _ = SafeArrayDestroy(made);
                return Err(e);
            }
        }
        Ok(made)
    }
}

fn numbers(items: &[f64]) -> Result<*mut SAFEARRAY> {
    // SAFETY: `made` holds `items.len()` doubles while it is locked.
    unsafe {
        let made = SafeArrayCreateVector(VT_R8, 0, items.len() as u32);
        if made.is_null() {
            return Err(Error::from_thread());
        }
        let mut data = std::ptr::null_mut();
        SafeArrayAccessData(made, &mut data)?;
        std::ptr::copy_nonoverlapping(items.as_ptr(), data.cast(), items.len());
        SafeArrayUnaccessData(made)?;
        Ok(made)
    }
}

fn objects(items: &[IUnknown]) -> Result<*mut SAFEARRAY> {
    array(VT_UNKNOWN, items, |i| i.as_raw().cast_const())
}

/// The window's own provider: the root of all.
struct Root(Arc<Window>);

/// The provider of one node.
struct Element {
    window: Arc<Window>,
    id: u64,
}

/// Part of the text of a node.
struct TextRange {
    window: Arc<Window>,
    /// The text when the range was made: offsets are into that.
    tree: Arc<Tree>,
    page: bool,
    /// What it may not leave, the node's text.
    within: Range<usize>,
    at: Mutex<Range<usize>>,
}

implement_decl! {
    impl Root as RootImpl: [
        IRawElementProviderSimple,
        IRawElementProviderFragment,
        IRawElementProviderFragmentRoot,
    ]
}

implement_decl! {
    impl Element as ElementImpl: [
        IRawElementProviderSimple,
        IRawElementProviderFragment,
        IInvokeProvider,
        IValueProvider,
        IRangeValueProvider,
        IToggleProvider,
        IExpandCollapseProvider,
        ISelectionItemProvider,
        ISelectionProvider,
        IScrollItemProvider,
        ITextProvider,
    ]
}

implement_decl! {
    impl TextRange as TextRangeImpl: [ITextRangeProvider]
}

fn simple(window: &Arc<Window>, id: u64) -> IRawElementProviderSimple {
    let window = Arc::clone(window);
    match id {
        WINDOW => Root(window).into(),
        _ => Element { window, id }.into(),
    }
}

fn fragment(window: &Arc<Window>, id: u64) -> IRawElementProviderFragment {
    let window = Arc::clone(window);
    match id {
        WINDOW => Root(window).into(),
        _ => Element { window, id }.into(),
    }
}

impl Root {
    fn id(&self) -> u64 {
        WINDOW
    }

    fn window(&self) -> &Arc<Window> {
        &self.0
    }

    fn pattern(&self, _: UIA_PATTERN_ID) -> Option<IUnknown> {
        None
    }

    fn host(&self) -> Result<IRawElementProviderSimple> {
        let api = api().ok_or_else(gone)?;
        let mut out = std::ptr::null_mut();
        // SAFETY: on success the out parameter holds an owned reference.
        unsafe {
            (api.host)(HWND(self.0.hwnd as *mut c_void), &mut out).ok()?;
            if out.is_null() {
                return Err(none());
            }
            Ok(IRawElementProviderSimple::from_raw(out))
        }
    }
}

impl Element {
    fn id(&self) -> u64 {
        self.id
    }

    fn window(&self) -> &Arc<Window> {
        &self.window
    }

    fn host(&self) -> Result<IRawElementProviderSimple> {
        Err(none())
    }

    /// Ask `with` about the node as it is now.
    fn node<T>(&self, with: impl FnOnce(&Shown, &Arc<Tree>, &Node) -> T) -> Result<T> {
        let shown = self.window.shown();
        let (tree, node) = shown.find(self.id).ok_or_else(gone)?;
        Ok(with(&shown, tree, node))
    }

    fn act(&self, action: Action) -> Result<()> {
        let off = self.node(|_, _, n| n.states.has(States::DISABLED))?;
        if off {
            return Err(Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32)));
        }
        (self.window.tell)(Some((self.id, action)));
        Ok(())
    }

    /// The interface for `pattern`, if the node can do that.
    fn pattern(&self, pattern: UIA_PATTERN_ID) -> Option<IUnknown> {
        let can = self
            .node(|shown, _, n| {
                let has = |s| n.states.has(s);
                let chosen = matches!(
                    n.role,
                    Role::Option | Role::Tab | Role::RadioButton | Role::TreeItem
                );
                match pattern {
                    UIA_InvokePatternId => {
                        has(States::CLICKABLE)
                            && !has(States::TOGGLES)
                            && !chosen
                            && n.role != Role::ComboBox
                    }
                    UIA_ValuePatternId => {
                        n.value.is_some() && !matches!(n.role, Role::Group | Role::Image)
                    }
                    UIA_RangeValuePatternId => n.meter.is_some(),
                    UIA_TogglePatternId => has(States::TOGGLES) && n.role != Role::RadioButton,
                    UIA_ExpandCollapsePatternId => has(States::EXPANDS) || n.role == Role::ComboBox,
                    UIA_SelectionItemPatternId => chosen,
                    UIA_SelectionPatternId => {
                        matches!(n.role, Role::ListBox | Role::TabList | Role::ComboBox)
                    }
                    UIA_ScrollItemPatternId => shown.is_page(n.id),
                    UIA_TextPatternId => matches!(n.role, Role::Document | Role::Edit),
                    _ => false,
                }
            })
            .unwrap_or(false);
        if !can {
            return None;
        }
        let window = Arc::clone(&self.window);
        let id = self.id;
        let made = ComObject::new(Element { window, id });
        Some(match pattern {
            UIA_InvokePatternId => made.to_interface::<IInvokeProvider>().into(),
            UIA_ValuePatternId => made.to_interface::<IValueProvider>().into(),
            UIA_RangeValuePatternId => made.to_interface::<IRangeValueProvider>().into(),
            UIA_TogglePatternId => made.to_interface::<IToggleProvider>().into(),
            UIA_ExpandCollapsePatternId => made.to_interface::<IExpandCollapseProvider>().into(),
            UIA_SelectionItemPatternId => made.to_interface::<ISelectionItemProvider>().into(),
            UIA_SelectionPatternId => made.to_interface::<ISelectionProvider>().into(),
            UIA_ScrollItemPatternId => made.to_interface::<IScrollItemProvider>().into(),
            UIA_TextPatternId => made.to_interface::<ITextProvider>().into(),
            _ => return None,
        })
    }

    /// The range `at` of the text of the node's tree (`None`: all of it).
    fn text(&self, at: Option<Range<usize>>) -> Result<ITextRangeProvider> {
        self.node(|shown, tree, node| {
            let clamp = |n: usize| n.clamp(node.text.start, node.text.end);
            let at = at.map_or(node.text.clone(), |r| clamp(r.start)..clamp(r.end));
            TextRange {
                window: Arc::clone(&self.window),
                tree: Arc::clone(tree),
                page: shown.is_page(node.id),
                within: node.text.clone(),
                at: Mutex::new(at),
            }
            .into()
        })
    }

    fn selection(&self) -> Result<Option<Range<usize>>> {
        self.node(|_, tree, node| {
            let selected = tree.selection.clone()?;
            let inside = selected.start >= node.text.start && selected.end <= node.text.end;
            inside.then_some(selected)
        })
    }
}

fn toggled(n: &Node) -> ToggleState {
    if n.states.has(States::MIXED) {
        ToggleState_Indeterminate
    } else if n.states.has(States::ON) {
        ToggleState_On
    } else {
        ToggleState_Off
    }
}

fn expanded(n: &Node) -> ExpandCollapseState {
    match n.states.has(States::EXPANDED) {
        true => ExpandCollapseState_Expanded,
        false => ExpandCollapseState_Collapsed,
    }
}

fn control_type(role: Role) -> UIA_CONTROLTYPE_ID {
    match role {
        Role::Group
        | Role::Paragraph
        | Role::Landmark(_)
        | Role::TabPanel
        | Role::Alert
        | Role::Status => UIA_GroupControlTypeId,
        Role::Window | Role::Dialog => UIA_WindowControlTypeId,
        Role::Document => UIA_DocumentControlTypeId,
        Role::Text | Role::Heading => UIA_TextControlTypeId,
        Role::Link => UIA_HyperlinkControlTypeId,
        Role::Button | Role::Switch => UIA_ButtonControlTypeId,
        Role::CheckBox => UIA_CheckBoxControlTypeId,
        Role::RadioButton => UIA_RadioButtonControlTypeId,
        Role::Edit => UIA_EditControlTypeId,
        Role::ComboBox => UIA_ComboBoxControlTypeId,
        Role::ListBox | Role::List => UIA_ListControlTypeId,
        Role::Option | Role::ListItem => UIA_ListItemControlTypeId,
        Role::Image => UIA_ImageControlTypeId,
        Role::Table => UIA_TableControlTypeId,
        Role::Row | Role::Cell => UIA_DataItemControlTypeId,
        Role::ColumnHeader | Role::RowHeader => UIA_HeaderItemControlTypeId,
        Role::TabList => UIA_TabControlTypeId,
        Role::Tab => UIA_TabItemControlTypeId,
        Role::Menu => UIA_MenuControlTypeId,
        Role::MenuBar => UIA_MenuBarControlTypeId,
        Role::MenuItem => UIA_MenuItemControlTypeId,
        Role::Tree => UIA_TreeControlTypeId,
        Role::TreeItem => UIA_TreeItemControlTypeId,
        Role::Slider => UIA_SliderControlTypeId,
        Role::Spinner => UIA_SpinnerControlTypeId,
        Role::ProgressBar => UIA_ProgressBarControlTypeId,
        Role::ScrollBar => UIA_ScrollBarControlTypeId,
        Role::Separator => UIA_SeparatorControlTypeId,
        Role::ToolBar => UIA_ToolBarControlTypeId,
        Role::ToolTip => UIA_ToolTipControlTypeId,
    }
}

/// How the kind of thing is said where the control type says too little.
fn spoken_type(role: Role) -> Option<&'static str> {
    Some(match role {
        Role::Heading => "heading",
        Role::Paragraph => "paragraph",
        Role::Switch => "toggle switch",
        Role::Alert => "alert",
        Role::Status => "status",
        Role::Dialog => "dialog",
        Role::TabPanel => "tab panel",
        Role::Row => "row",
        Role::Cell => "cell",
        Role::Landmark(l) => landmark(l).1,
        _ => return None,
    })
}

fn landmark(l: Landmark) -> (UIA_LANDMARKTYPE_ID, &'static str) {
    let custom = UIA_CustomLandmarkTypeId;
    match l {
        Landmark::Banner => (custom, "banner"),
        Landmark::Complementary => (custom, "complementary"),
        Landmark::ContentInfo => (custom, "content information"),
        Landmark::Form => (UIA_FormLandmarkTypeId, "form"),
        Landmark::Main => (UIA_MainLandmarkTypeId, "main"),
        Landmark::Navigation => (UIA_NavigationLandmarkTypeId, "navigation"),
        Landmark::Region => (custom, "region"),
        Landmark::Search => (UIA_SearchLandmarkTypeId, "search"),
    }
}

/// Property `id` of `node`; `None`: not told.
fn property(shown: &Shown, node: &Node, id: UIA_PROPERTY_ID) -> Option<VARIANT> {
    let text = |t: &str| (!t.is_empty()).then(|| VARIANT::from(t));
    let count = |n: u32| (n > 0).then(|| VARIANT::from(n as i32));
    let has = |s| node.states.has(s);
    Some(match id {
        UIA_NamePropertyId => return text(&node.name),
        UIA_ControlTypePropertyId => control_type(node.role).0.into(),
        UIA_LocalizedControlTypePropertyId => return spoken_type(node.role).map(Into::into),
        UIA_FrameworkIdPropertyId => "Lumen".into(),
        UIA_ProcessIdPropertyId => (std::process::id() as i32).into(),
        UIA_FullDescriptionPropertyId | UIA_HelpTextPropertyId => return text(&node.description),
        UIA_AcceleratorKeyPropertyId => return text(&node.shortcut),
        UIA_IsEnabledPropertyId => (!has(States::DISABLED)).into(),
        UIA_IsKeyboardFocusablePropertyId => has(States::FOCUSABLE).into(),
        UIA_HasKeyboardFocusPropertyId => (shown.active && shown.focus() == node.id).into(),
        UIA_IsPasswordPropertyId => has(States::PASSWORD).into(),
        UIA_IsRequiredForFormPropertyId => has(States::REQUIRED).into(),
        UIA_IsDataValidForFormPropertyId => (!has(States::INVALID)).into(),
        UIA_IsControlElementPropertyId => true.into(),
        UIA_IsContentElementPropertyId => (node.role != Role::Separator).into(),
        UIA_IsDialogPropertyId => (node.role == Role::Dialog).into(),
        UIA_IsOffscreenPropertyId => {
            (has(States::OFFSCREEN) || shown.hidden(node.rect, shown.is_page(node.id))).into()
        }
        UIA_HeadingLevelPropertyId if node.role == Role::Heading => {
            (HeadingLevel1.0 + i32::from(node.level.clamp(1, 9)) - 1).into()
        }
        UIA_LevelPropertyId => return count(node.level.into()),
        UIA_PositionInSetPropertyId => return count(node.place.0),
        UIA_SizeOfSetPropertyId => return count(node.place.1),
        UIA_LandmarkTypePropertyId | UIA_LocalizedLandmarkTypePropertyId => {
            let Role::Landmark(l) = node.role else {
                return None;
            };
            let (kind, name) = landmark(l);
            match id {
                UIA_LandmarkTypePropertyId => kind.0.into(),
                _ => name.into(),
            }
        }
        UIA_LiveSettingPropertyId if has(States::LIVE) => match has(States::ASSERTIVE) {
            true => Assertive.0.into(),
            false => Polite.0.into(),
        },
        _ => return None,
    })
}

macro_rules! provider {
    ($name:ident) => {
        impl IRawElementProviderSimple_Impl for $name {
            fn ProviderOptions(&self) -> Result<ProviderOptions> {
                Ok(ProviderOptions_ServerSideProvider)
            }

            fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
                self.pattern(pattern).ok_or_else(none)
            }

            fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
                let shown = self.window().shown();
                let (_, node) = shown.find(self.id()).ok_or_else(gone)?;
                Ok(property(&shown, node, id).unwrap_or_default())
            }

            fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
                self.host()
            }
        }

        impl IRawElementProviderFragment_Impl for $name {
            fn Navigate(&self, to: NavigateDirection) -> Result<IRawElementProviderFragment> {
                let shown = self.window().shown();
                let id = self.id();
                shown.find(id).ok_or_else(gone)?;
                let found = match to {
                    NavigateDirection_Parent => shown.parent(id),
                    NavigateDirection_NextSibling => shown.sibling(id, true),
                    NavigateDirection_PreviousSibling => shown.sibling(id, false),
                    NavigateDirection_FirstChild => shown.children(id).first().copied(),
                    NavigateDirection_LastChild => shown.children(id).last().copied(),
                    _ => None,
                };
                Ok(fragment(self.window(), found.ok_or_else(none)?))
            }

            fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
                if self.id() == WINDOW {
                    // (Windows knows the window's.)
                    return Err(none());
                }
                array(VT_I4, &runtime_id(self.id()), |n| (&raw const *n).cast())
            }

            fn BoundingRectangle(&self) -> Result<UiaRect> {
                let shown = self.window().shown();
                let (_, node) = shown.find(self.id()).ok_or_else(gone)?;
                let place = shown.place(node.rect, shown.is_page(node.id));
                Ok(self.window().on_screen(place))
            }

            fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
                Err(none())
            }

            fn SetFocus(&self) -> Result<()> {
                (self.window().tell)(Some((self.id(), Action::Focus)));
                Ok(())
            }

            fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
                Ok(Root(Arc::clone(self.window())).into())
            }
        }
    };
}

provider!(RootImpl);
provider!(ElementImpl);

impl IRawElementProviderFragmentRoot_Impl for RootImpl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let at = self.0.in_window(x, y);
        Ok(fragment(&self.0, self.0.shown().at(at)))
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        Ok(fragment(&self.0, self.0.shown().focus()))
    }
}

impl IInvokeProvider_Impl for ElementImpl {
    fn Invoke(&self) -> Result<()> {
        self.act(Action::Click)
    }
}

impl IScrollItemProvider_Impl for ElementImpl {
    fn ScrollIntoView(&self) -> Result<()> {
        self.act(Action::ScrollIntoView)
    }
}

impl IValueProvider_Impl for ElementImpl {
    fn SetValue(&self, value: &PCWSTR) -> Result<()> {
        if IValueProvider_Impl::IsReadOnly(self)?.as_bool() {
            return Err(invalid());
        }
        // SAFETY: the client's string ends in a zero and lives for the call.
        let value = unsafe { value.to_string() }.map_err(|_| invalid())?;
        self.act(Action::SetValue(value))
    }

    fn Value(&self) -> Result<BSTR> {
        self.node(|_, _, n| BSTR::from(n.value.as_deref().unwrap_or_default()))
    }

    fn IsReadOnly(&self) -> Result<BOOL> {
        self.node(|_, _, n| (n.role != Role::Edit || n.states.has(States::READ_ONLY)).into())
    }
}

impl IRangeValueProvider_Impl for ElementImpl {
    fn SetValue(&self, value: f64) -> Result<()> {
        if IRangeValueProvider_Impl::IsReadOnly(self)?.as_bool() {
            return Err(invalid());
        }
        self.act(Action::SetValue(value.to_string()))
    }

    fn Value(&self) -> Result<f64> {
        self.node(|_, _, n| n.meter.unwrap_or_default().now)
    }

    fn IsReadOnly(&self) -> Result<BOOL> {
        self.node(|_, _, n| (n.role != Role::Slider || n.states.has(States::READ_ONLY)).into())
    }

    fn Maximum(&self) -> Result<f64> {
        self.node(|_, _, n| n.meter.unwrap_or_default().max)
    }

    fn Minimum(&self) -> Result<f64> {
        self.node(|_, _, n| n.meter.unwrap_or_default().min)
    }

    fn LargeChange(&self) -> Result<f64> {
        self.node(|_, _, n| n.meter.map_or(0.0, |m| (m.max - m.min) / 10.0))
    }

    fn SmallChange(&self) -> Result<f64> {
        self.node(|_, _, n| n.meter.map_or(0.0, |m| (m.max - m.min) / 100.0))
    }
}

impl IToggleProvider_Impl for ElementImpl {
    fn Toggle(&self) -> Result<()> {
        self.act(Action::Click)
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        self.node(|_, _, n| toggled(n))
    }
}

impl IExpandCollapseProvider_Impl for ElementImpl {
    fn Expand(&self) -> Result<()> {
        match self.ExpandCollapseState()? {
            ExpandCollapseState_Expanded => Ok(()),
            _ => self.act(Action::Click),
        }
    }

    fn Collapse(&self) -> Result<()> {
        match self.ExpandCollapseState()? {
            ExpandCollapseState_Expanded => self.act(Action::Click),
            _ => Ok(()),
        }
    }

    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
        self.node(|_, _, n| expanded(n))
    }
}

impl ISelectionItemProvider_Impl for ElementImpl {
    fn Select(&self) -> Result<()> {
        self.act(Action::Click)
    }

    fn AddToSelection(&self) -> Result<()> {
        match self.IsSelected()?.as_bool() {
            true => Ok(()),
            false => self.act(Action::Click),
        }
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        Err(invalid())
    }

    fn IsSelected(&self) -> Result<BOOL> {
        self.node(|_, _, n| {
            let on = match n.role {
                Role::RadioButton => States::ON,
                _ => States::SELECTED,
            };
            n.states.has(on).into()
        })
    }

    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        let parent = self.window.shown().parent(self.id).ok_or_else(none)?;
        Ok(simple(&self.window, parent))
    }
}

impl ISelectionProvider_Impl for ElementImpl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let chosen: Vec<IUnknown> = self.node(|_, tree, n| {
            tree.children(n)
                .filter(|c| c.states.has(States::SELECTED))
                .map(|c| simple(&self.window, c.id).into())
                .collect()
        })?;
        objects(&chosen)
    }

    fn CanSelectMultiple(&self) -> Result<BOOL> {
        self.node(|_, _, n| n.states.has(States::MULTIPLE).into())
    }

    fn IsSelectionRequired(&self) -> Result<BOOL> {
        self.node(|_, _, n| (n.role == Role::TabList).into())
    }
}

/// The node behind one of this module's providers.
fn id_behind(provider: &IRawElementProviderSimple) -> Result<u64> {
    let fragment: IRawElementProviderFragment = provider.cast()?;
    // SAFETY: `GetRuntimeId` hands over an array of our three numbers (or
    // none for the window), which is read within its bounds and destroyed
    // once.
    unsafe {
        let array = fragment.GetRuntimeId()?;
        if array.is_null() {
            return Ok(WINDOW);
        }
        let mut parts = [0u32; 3];
        let mut read = Ok(());
        for (i, part) in parts.iter_mut().enumerate() {
            let to = (&raw mut *part).cast();
            read = read.and(SafeArrayGetElement(array, &(i as i32), to));
        }
        let _ = SafeArrayDestroy(array);
        read?;
        Ok(u64::from(parts[1]) << 32 | u64::from(parts[2]))
    }
}

impl ITextProvider_Impl for ElementImpl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        match self.selection()? {
            Some(at) => objects(&[self.text(Some(at))?.into()]),
            None => objects(&[]),
        }
    }

    fn GetVisibleRanges(&self) -> Result<*mut SAFEARRAY> {
        let seen = self.node(|shown, tree, node| {
            let page = shown.is_page(node.id);
            let runs = || tree.runs.iter().filter(|r| !shown.hidden(r.rect, page));
            Some(runs().next()?.text.start..runs().next_back()?.text.end)
        })?;
        match seen {
            Some(at) => objects(&[self.text(Some(at))?.into()]),
            None => objects(&[]),
        }
    }

    fn RangeFromChild(&self, child: Ref<IRawElementProviderSimple>) -> Result<ITextRangeProvider> {
        let id = id_behind(child.ok()?)?;
        let at = self.node(|_, tree, _| tree.get(id).map(|n| n.text.clone()))?;
        self.text(Some(at.ok_or_else(invalid)?))
    }

    fn RangeFromPoint(&self, point: &UiaPoint) -> Result<ITextRangeProvider> {
        let p = self.window.in_window(point.x, point.y);
        let at = self.node(|shown, tree, node| {
            let p = match shown.is_page(node.id) {
                true => shown.in_page(p),
                false => Point::new(p.x / shown.scale, p.y / shown.scale),
            };
            tree.text_at(p.x, p.y)
        })?;
        self.text(Some(at..at))
    }

    fn DocumentRange(&self) -> Result<ITextRangeProvider> {
        self.text(None)
    }

    fn SupportedTextSelection(&self) -> Result<SupportedTextSelection> {
        self.node(
            |shown, _, n| match shown.is_page(n.id) && n.role == Role::Edit {
                true => SupportedTextSelection_Single,
                false => SupportedTextSelection_None,
            },
        )
    }
}

fn unit(unit: TextUnit) -> Unit {
    match unit {
        TextUnit_Character => Unit::Character,
        TextUnit_Word => Unit::Word,
        TextUnit_Line => Unit::Line,
        TextUnit_Paragraph => Unit::Paragraph,
        // (Nothing here has pages, or formats that are told.)
        _ => Unit::All,
    }
}

impl TextRange {
    fn at(&self) -> MutexGuard<'_, Range<usize>> {
        self.at.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with(&self, at: Range<usize>) -> ITextRangeProvider {
        TextRange {
            window: Arc::clone(&self.window),
            tree: Arc::clone(&self.tree),
            page: self.page,
            within: self.within.clone(),
            at: Mutex::new(at),
        }
        .into()
    }

    /// `pos` moved by `count` units, and by how many it went.
    fn moved(&self, mut pos: usize, by: Unit, count: i32) -> (usize, i32) {
        let mut went = 0;
        while went != count {
            let next = match count > 0 {
                true => self.tree.next_unit(by, pos, &self.within),
                false => self.tree.unit_start(by, pos, false, &self.within),
            };
            if next == pos {
                break;
            }
            pos = next;
            went += count.signum();
        }
        (pos, went)
    }

    /// The deepest node whose text holds all of the range.
    fn enclosing(&self) -> Option<&Node> {
        let at = self.at().clone();
        let holds = |n: &&Node| {
            let ends = at.end <= n.text.end;
            n.text.start <= at.start && ends && self.within.start <= n.text.start
        };
        let nodes = self.tree.nodes.iter();
        nodes
            .filter(holds)
            .min_by_key(|n| (n.text.len(), std::cmp::Reverse(n.id)))
    }

    /// The end of `range` it names.
    fn endpoint(range: &Ref<ITextRangeProvider>, which: TextPatternRangeEndpoint) -> Result<usize> {
        let range = range.ok()?;
        // SAFETY: UI Automation hands a provider only ranges that provider
        // made, all of which are `TextRange`s.
        let other: &TextRange = unsafe { windows::core::AsImpl::as_impl(range) };
        let at = other.at();
        Ok(match which {
            TextPatternRangeEndpoint_Start => at.start,
            _ => at.end,
        })
    }

    fn set(&self, which: TextPatternRangeEndpoint, pos: usize) {
        let mut at = self.at();
        *at = match which {
            TextPatternRangeEndpoint_Start => pos..at.end.max(pos),
            _ => at.start.min(pos)..pos,
        };
    }
}

impl ITextRangeProvider_Impl for TextRangeImpl {
    fn Clone(&self) -> Result<ITextRangeProvider> {
        let at = self.at().clone();
        Ok(self.with(at))
    }

    fn Compare(&self, other: Ref<ITextRangeProvider>) -> Result<BOOL> {
        let start = TextRange::endpoint(&other, TextPatternRangeEndpoint_Start)?;
        let end = TextRange::endpoint(&other, TextPatternRangeEndpoint_End)?;
        Ok((*self.at() == (start..end)).into())
    }

    fn CompareEndpoints(
        &self,
        mine: TextPatternRangeEndpoint,
        other: Ref<ITextRangeProvider>,
        theirs: TextPatternRangeEndpoint,
    ) -> Result<i32> {
        let theirs = TextRange::endpoint(&other, theirs)?;
        let at = self.at();
        let mine = match mine {
            TextPatternRangeEndpoint_Start => at.start,
            _ => at.end,
        };
        Ok(mine.cmp(&theirs) as i32)
    }

    fn ExpandToEnclosingUnit(&self, by: TextUnit) -> Result<()> {
        let mut at = self.at();
        let start = self.tree.unit_start(unit(by), at.start, true, &self.within);
        // (At the very end: the last one.)
        let start = match start == self.within.end {
            true => self.tree.unit_start(unit(by), start, false, &self.within),
            false => start,
        };
        *at = start..self.tree.next_unit(unit(by), start, &self.within);
        Ok(())
    }

    fn FindAttribute(
        &self,
        _: UIA_TEXTATTRIBUTE_ID,
        _: &VARIANT,
        _: BOOL,
    ) -> Result<ITextRangeProvider> {
        Err(none())
    }

    fn FindText(&self, text: &BSTR, back: BOOL, ignore_case: BOOL) -> Result<ITextRangeProvider> {
        let at = self.at().clone();
        let wanted = String::from_utf16_lossy(text);
        let hay = &self.tree.text[at.clone()];
        if wanted.is_empty() {
            return Err(none());
        }
        let same = |i: usize| match hay.get(i..i + wanted.len()) {
            Some(part) if ignore_case.as_bool() => part.to_lowercase() == wanted.to_lowercase(),
            Some(part) => part == wanted,
            None => false,
        };
        let mut starts = 0..(hay.len() + 1).saturating_sub(wanted.len());
        let found = match back.as_bool() {
            true => starts.rfind(|&i| same(i)),
            false => starts.find(|&i| same(i)),
        };
        let start = at.start + found.ok_or_else(none)?;
        Ok(self.with(start..start + wanted.len()))
    }

    fn GetAttributeValue(&self, attribute: UIA_TEXTATTRIBUTE_ID) -> Result<VARIANT> {
        let told = match attribute {
            UIA_IsReadOnlyAttributeId => {
                let edit = self.enclosing().is_some_and(|n| n.role == Role::Edit);
                Some((!edit).into())
            }
            UIA_StyleIdAttributeId => {
                let mut node = self.enclosing();
                while let Some(n) = node.filter(|n| n.role != Role::Heading) {
                    node = self.tree.parent(n);
                }
                node.map(|n| {
                    let level = i32::from(n.level.clamp(1, 9));
                    VARIANT::from(StyleId_Heading1.0 + level - 1)
                })
            }
            _ => None,
        };
        if let Some(value) = told {
            return Ok(value);
        }
        let api = api().ok_or_else(gone)?;
        let mut out = std::ptr::null_mut();
        // SAFETY: on success the out parameter holds an owned reference to
        // the object that means "not told".
        let value = unsafe {
            (api.unsupported)(&mut out).ok()?;
            IUnknown::from_raw(out)
        };
        Ok(value.into())
    }

    fn GetBoundingRectangles(&self) -> Result<*mut SAFEARRAY> {
        let shown = self.window.shown();
        let mut out = Vec::new();
        for rect in self.tree.places(&self.at()) {
            if !shown.hidden(rect, self.page) {
                let r = self.window.on_screen(shown.place(rect, self.page));
                out.extend([r.left, r.top, r.width, r.height]);
            }
        }
        numbers(&out)
    }

    fn GetEnclosingElement(&self) -> Result<IRawElementProviderSimple> {
        let node = self.enclosing().ok_or_else(none)?;
        Ok(simple(&self.window, node.id))
    }

    fn GetText(&self, max: i32) -> Result<BSTR> {
        let text = &self.tree.text[self.at().clone()];
        Ok(match usize::try_from(max) {
            Ok(max) => {
                let units: Vec<u16> = text.encode_utf16().take(max).collect();
                BSTR::from_wide(&units)
            }
            Err(_) => BSTR::from(text),
        })
    }

    fn Move(&self, by: TextUnit, count: i32) -> Result<i32> {
        let mut at = self.at();
        let caret = at.is_empty();
        let by = unit(by);
        let from = self.tree.unit_start(by, at.start, true, &self.within);
        let (mut pos, mut went) = self.moved(if caret { at.start } else { from }, by, count);
        if !caret && pos == self.within.end && went > 0 {
            // (Nothing begins at the end.)
            pos = self.tree.unit_start(by, pos, false, &self.within);
            went -= 1;
        }
        *at = match caret {
            true => pos..pos,
            false => pos..self.tree.next_unit(by, pos, &self.within),
        };
        Ok(went)
    }

    fn MoveEndpointByUnit(
        &self,
        which: TextPatternRangeEndpoint,
        by: TextUnit,
        count: i32,
    ) -> Result<i32> {
        let from = match which {
            TextPatternRangeEndpoint_Start => self.at().start,
            _ => self.at().end,
        };
        let (pos, went) = self.moved(from, unit(by), count);
        self.set(which, pos);
        Ok(went)
    }

    fn MoveEndpointByRange(
        &self,
        which: TextPatternRangeEndpoint,
        other: Ref<ITextRangeProvider>,
        theirs: TextPatternRangeEndpoint,
    ) -> Result<()> {
        let pos = TextRange::endpoint(&other, theirs)?;
        self.set(which, pos.clamp(self.within.start, self.within.end));
        Ok(())
    }

    fn Select(&self) -> Result<()> {
        let fits = |n: &&Node| n.role == Role::Edit && n.text == self.within;
        let field = self.tree.nodes.iter().find(fits);
        let field = field.filter(|_| self.page).ok_or_else(invalid)?;
        let at = self.at().clone();
        let from = self.within.start;
        let action = Action::Select(at.start - from, at.end - from);
        (self.window.tell)(Some((field.id, action)));
        Ok(())
    }

    fn AddToSelection(&self) -> Result<()> {
        Err(invalid())
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        Err(invalid())
    }

    fn ScrollIntoView(&self, _: BOOL) -> Result<()> {
        let node = self.enclosing().ok_or_else(gone)?;
        if self.page {
            (self.window.tell)(Some((node.id, Action::ScrollIntoView)));
        }
        Ok(())
    }

    fn GetChildren(&self) -> Result<*mut SAFEARRAY> {
        let at = self.at().clone();
        let Some(node) = self.enclosing() else {
            return objects(&[]);
        };
        let inside: Vec<IUnknown> = self
            .tree
            .children(node)
            .filter(|c| c.role != Role::Text)
            .filter(|c| c.text.start < at.end && c.text.end > at.start)
            .map(|c| simple(&self.window, c.id).into())
            .collect();
        objects(&inside)
    }
}
