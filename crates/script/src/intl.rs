//! ECMA-402 `Intl` backend: the Windows system ICU (`icu.dll`, the
//! version-less ICU C API shipped since Windows 10 1903) plus the system UI
//! language from `kernel32`.
//!
//! The script-visible API stays in the `intl` lazy chunk; this module only
//! turns a small, stable native surface into ICU calls and keeps one bounded
//! LRU of ICU formatter objects per JS thread (dropped with the context).
//! Everything below `icu` is safe Rust; the module is the crate's second
//! `unsafe` island (PLAN.md §2.1). Invariants documented at the module:
//! every ICU object is created and destroyed here, is never sent across
//! threads, and pointers are only used while their owner is alive.

use rquickjs::{Ctx, Exception, Function, Object, Result};

/// UI language of the system, as a BCP-47 tag (`en-US` fallback).
pub(crate) fn system_locale() -> String {
    #[cfg(windows)]
    {
        backend::ui_language()
    }
    #[cfg(not(windows))]
    {
        "en-US".to_owned()
    }
}

/// `Date`'s local time zone from ICU, as V8 (historical offsets and DST
/// per instant, the long zone name in `toString`): QuickJS alone used the
/// current Windows bias for every date (`new Date(2020, 6).getTimezoneOffset()`
/// was 0 in a UK winter; Chrome -60). Once per process.
pub(crate) fn install_time_zone_hook() {
    #[cfg(windows)]
    backend::install_time_zone_hook();
}

/// Free the formatter caches of this thread (the context is going away).
pub(crate) fn clear_cache() {
    #[cfg(windows)]
    backend::clear_cache();
}

/// Natives for the `intl` chunk (`N.intl()`), built when it first loads.
pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    #[cfg(windows)]
    {
        backend::install(ctx)
    }
    #[cfg(not(windows))]
    {
        let n = crate::natives::private_object(ctx)?;
        n.set(
            "backend",
            Function::new(ctx.clone(), || -> String { String::new() })?,
        )?;
        n.set(
            "defaultLocale",
            Function::new(ctx.clone(), || -> String { system_locale() })?,
        )?;
        Ok(n)
    }
}

#[cfg(windows)]
mod backend {
    use super::*;
    use std::cell::RefCell;

    /// One cached ICU object per kind and `(locale, options)` key.
    const MAX_FORMATTERS: usize = 16;

    struct Slot<T> {
        key: String,
        value: T,
    }

    fn key(locale: &str, opts: &str) -> String {
        let mut k = String::with_capacity(locale.len() + opts.len() + 1);
        k.push_str(locale);
        k.push('\u{1f}');
        k.push_str(opts);
        k
    }

    /// Move-to-back LRU: a hit is reinserted, a miss is created (or the
    /// oldest entry is dropped, closing its ICU object).
    type IcuResult<T> = std::result::Result<T, String>;

    fn cached<T>(
        list: &mut Vec<Slot<T>>,
        k: String,
        make: impl FnOnce() -> IcuResult<T>,
    ) -> IcuResult<&mut T> {
        if let Some(i) = list.iter().position(|s| s.key == k) {
            let slot = list.remove(i);
            list.push(slot);
            return Ok(&mut list.last_mut().expect("just pushed").value);
        }
        if list.len() >= MAX_FORMATTERS {
            list.remove(0);
        }
        let value = make()?;
        list.push(Slot { key: k, value });
        Ok(&mut list.last_mut().expect("just pushed").value)
    }

    #[derive(Default)]
    pub(crate) struct Cache {
        dates: Vec<Slot<icu::DateFmt>>,
        nums: Vec<Slot<icu::NumFmt>>,
        colls: Vec<Slot<icu::Collator>>,
        /// Collators of `Intl.Collator` objects, by the id their `compare`
        /// function holds (`collId`/`collCompare`: no per-call lookup).
        coll_ids: Vec<Slot<icu::Collator>>,
        plurals: Vec<Slot<icu::PluralRules>>,
        rels: Vec<Slot<icu::RelativeFmt>>,
        lists: Vec<Slot<icu::ListFmt>>,
        displays: Vec<Slot<icu::DisplayNames>>,
        breaks: Vec<Slot<icu::BreakIter>>,
    }

    thread_local! {
        static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
    }

    /// `localeCompare` without locales/options on printable-ASCII strings
    /// (most page sorts) without leaving C: `B.asciiCompare(a, b)` is a raw
    /// QuickJS function (no rquickjs argument marshalling, no string
    /// copies) returning -1/0/1 from the default collator's ASCII order,
    /// or `undefined` when it does not apply (the caller then compares
    /// through ICU as before).
    #[allow(unsafe_code)]
    mod fast {
        use std::sync::LazyLock;

        use rquickjs::{Ctx, Function, Result, Value, qjs};

        use super::icu::AsciiOrder;

        /// The order of `new Intl.Collator()` (the UI language's collator).
        static ORDER: LazyLock<Option<AsciiOrder>> =
            LazyLock::new(|| AsciiOrder::for_locale(&super::ui_language()));

        fn order() -> Option<&'static AsciiOrder> {
            ORDER.as_ref()
        }

        /// # Safety
        /// Called by QuickJS with a live `ctx` and `argc` valid values at
        /// `argv`.
        unsafe extern "C" fn ascii_compare(
            ctx: *mut qjs::JSContext,
            _this: qjs::JSValue,
            argc: std::ffi::c_int,
            argv: *mut qjs::JSValue,
        ) -> qjs::JSValue {
            let undefined = qjs::JS_MKVAL(qjs::JS_TAG_UNDEFINED, 0);
            if argc < 2 {
                return undefined;
            }
            // SAFETY: QuickJS passes `argc` (≥ 2) readable values. The
            // C strings are borrowed from `a`/`b` (or freshly allocated for
            // non-ASCII text), read while those values are alive, and
            // released once each with `JS_FreeCString`. Converting a
            // string only fails when out of memory, leaving the exception
            // pending for the returned `JS_EXCEPTION`.
            unsafe {
                let (a, b) = (*argv, *argv.add(1));
                if !qjs::JS_IsString(a) || !qjs::JS_IsString(b) {
                    return undefined;
                }
                let Some(order) = order() else {
                    return undefined;
                };
                let (mut la, mut lb) = (0, 0);
                let pa = qjs::JS_ToCStringLen2(ctx, &mut la, a, false);
                if pa.is_null() {
                    return qjs::JS_MKVAL(qjs::JS_TAG_EXCEPTION, 0);
                }
                let pb = qjs::JS_ToCStringLen2(ctx, &mut lb, b, false);
                if pb.is_null() {
                    qjs::JS_FreeCString(ctx, pa);
                    return qjs::JS_MKVAL(qjs::JS_TAG_EXCEPTION, 0);
                }
                let r = order.compare(
                    std::slice::from_raw_parts(pa.cast::<u8>(), la as usize),
                    std::slice::from_raw_parts(pb.cast::<u8>(), lb as usize),
                );
                qjs::JS_FreeCString(ctx, pa);
                qjs::JS_FreeCString(ctx, pb);
                match r {
                    Some(r) => qjs::JS_MKVAL(qjs::JS_TAG_INT, r),
                    None => undefined,
                }
            }
        }

        pub(super) fn ascii_compare_function<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
            // SAFETY: `ctx` is live (we are inside `Context::with`); the new
            // function value (or the exception marker) is owned and handed
            // to `Value::from_raw`.
            let value = unsafe {
                let raw = qjs::JS_NewCFunction2(
                    ctx.as_raw().as_ptr(),
                    Some(ascii_compare),
                    c"asciiCompare".as_ptr(),
                    2,
                    qjs::JSCFunctionEnum_JS_CFUNC_generic,
                    0,
                );
                if qjs::JS_IsException(raw) {
                    return Err(rquickjs::Error::Exception);
                }
                Value::from_raw(ctx.clone(), raw)
            };
            value.into_function().ok_or(rquickjs::Error::Unknown)
        }
    }

    /// The ASCII fast path orders exactly as ICU: every pair of short
    /// strings over printable ASCII (punctuation, digits, case variants).
    #[test]
    fn ascii_order_matches_icu() {
        icu::AsciiOrder::check_against_icu("en-US");
        icu::AsciiOrder::check_against_icu("en-GB");
    }

    pub(super) fn clear_cache() {
        CACHE.with(|c| {
            let mut c = c.borrow_mut();
            // Ids stay valid for the thread's lifetime: other realms of this
            // thread (same-origin frames) may still hold them.
            let coll_ids = std::mem::take(&mut c.coll_ids);
            *c = Cache {
                coll_ids,
                ..Cache::default()
            };
        });
    }

    pub(super) fn ui_language() -> String {
        icu::system_locale()
    }

    pub(super) fn install_time_zone_hook() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(icu::install_time_zone_hook);
    }

    impl Cache {
        fn date(&mut self, ctx: &Ctx<'_>, locale: &str, opts: &str, ms: f64) -> Result<String> {
            let f = cached(&mut self.dates, key(locale, opts), || {
                icu::DateFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.format(ms).map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn date_parts(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            ms: f64,
        ) -> Result<Vec<String>> {
            let f = cached(&mut self.dates, key(locale, opts), || {
                icu::DateFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.parts(ms).map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn date_range(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            a: f64,
            b: f64,
        ) -> Result<String> {
            let f = cached(&mut self.dates, key(locale, opts), || {
                icu::DateFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.range(a, b).map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn date_resolved(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
        ) -> Result<Vec<String>> {
            let f = cached(&mut self.dates, key(locale, opts), || {
                icu::DateFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            Ok(f.resolved())
        }

        fn num(&mut self, ctx: &Ctx<'_>, locale: &str, opts: &str, n: f64) -> Result<String> {
            let f = cached(&mut self.nums, key(locale, opts), || {
                icu::NumFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.format(n).map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn num_decimal(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            decimal: &str,
        ) -> Result<String> {
            let f = cached(&mut self.nums, key(locale, opts), || {
                icu::NumFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.format_decimal(decimal)
                .map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn num_parts(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            n: f64,
        ) -> Result<Vec<String>> {
            let f = cached(&mut self.nums, key(locale, opts), || {
                icu::NumFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.parts(n).map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn num_range(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            a: f64,
            b: f64,
        ) -> Result<String> {
            let f = cached(&mut self.nums, key(locale, opts), || {
                icu::NumFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            let sa = f.format(a).map_err(|e| Exception::throw_message(ctx, &e))?;
            let sb = f.format(b).map_err(|e| Exception::throw_message(ctx, &e))?;
            Ok(if sa == sb {
                sa
            } else {
                format!("{sa} – {sb}")
            })
        }

        fn num_resolved(&mut self, ctx: &Ctx<'_>, locale: &str, opts: &str) -> Result<Vec<String>> {
            let f = cached(&mut self.nums, key(locale, opts), || {
                icu::NumFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            Ok(f.resolved())
        }

        fn compare(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            a: &str,
            b: &str,
        ) -> Result<i32> {
            let f = cached(&mut self.colls, key(locale, opts), || {
                icu::Collator::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.compare(a, b)
                .map_err(|e| Exception::throw_message(ctx, &e))
        }

        /// A stable id for the collator of `(locale, opts)`; `-1` when it
        /// cannot be opened or too many are in use (the caller compares
        /// through [`Cache::compare`], which reports errors).
        fn coll_id(&mut self, locale: &str, opts: &str) -> i32 {
            let k = key(locale, opts);
            if let Some(i) = self.coll_ids.iter().position(|s| s.key == k) {
                return i as i32;
            }
            if self.coll_ids.len() >= MAX_FORMATTERS {
                return -1;
            }
            match icu::Collator::open(locale, opts) {
                Ok(value) => {
                    self.coll_ids.push(Slot { key: k, value });
                    self.coll_ids.len() as i32 - 1
                }
                Err(_) => -1,
            }
        }

        fn coll_compare(&self, ctx: &Ctx<'_>, id: i32, a: &str, b: &str) -> Result<i32> {
            let coll = usize::try_from(id)
                .ok()
                .and_then(|i| self.coll_ids.get(i))
                .ok_or_else(|| Exception::throw_message(ctx, "unknown collator"))?;
            coll.value
                .compare(a, b)
                .map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn coll_resolved(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
        ) -> Result<Vec<String>> {
            let f = cached(&mut self.colls, key(locale, opts), || {
                icu::Collator::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            Ok(f.resolved())
        }

        fn plural(&mut self, ctx: &Ctx<'_>, locale: &str, opts: &str, n: f64) -> Result<String> {
            let f = cached(&mut self.plurals, key(locale, opts), || {
                icu::PluralRules::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.select(n).map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn plural_categories(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
        ) -> Result<Vec<String>> {
            let f = cached(&mut self.plurals, key(locale, opts), || {
                icu::PluralRules::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.categories()
                .map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn relative(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            n: f64,
            unit: &str,
        ) -> Result<String> {
            let f = cached(&mut self.rels, key(locale, opts), || {
                icu::RelativeFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.format(n, unit)
                .map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn relative_parts(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            n: f64,
            unit: &str,
        ) -> Result<Vec<String>> {
            let f = cached(&mut self.rels, key(locale, opts), || {
                icu::RelativeFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.parts(n, unit)
                .map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn list(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            items: Vec<String>,
        ) -> Result<String> {
            let f = cached(&mut self.lists, key(locale, opts), || {
                icu::ListFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.format(&items)
                .map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn list_parts(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            items: Vec<String>,
        ) -> Result<Vec<String>> {
            let f = cached(&mut self.lists, key(locale, opts), || {
                icu::ListFmt::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.parts(&items)
                .map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn display(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            opts: &str,
            code: &str,
        ) -> Result<Option<String>> {
            let f = cached(&mut self.displays, key(locale, opts), || {
                icu::DisplayNames::open(locale, opts)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.of(code).map_err(|e| Exception::throw_message(ctx, &e))
        }

        fn segment(
            &mut self,
            ctx: &Ctx<'_>,
            locale: &str,
            granularity: &str,
            input: &str,
        ) -> Result<Vec<String>> {
            let k = key(locale, granularity);
            let f = cached(&mut self.breaks, k, || {
                icu::BreakIter::open(locale, granularity)
            })
            .map_err(|e| Exception::throw_message(ctx, &e))?;
            f.segments(input)
                .map_err(|e| Exception::throw_message(ctx, &e))
        }
    }

    /// The names of regions (`r`), languages (`l`) and currencies (`c`) that
    /// Windows words otherwise than Chromium (`Turkey` for `Türkiye`; pages
    /// compare them with what their server wrote), by language: a line
    /// `=language`, then `rTR name` sorted.
    static CHROME_NAMES: &str = include_str!("intl_names.txt");

    fn chrome_name(locale: &str, name_type: &str, code: &str) -> Option<&'static str> {
        let kind = match name_type {
            "region" => "r",
            "language" => "l",
            "currency" => "c",
            _ => return None,
        };
        let of = |language: &str| {
            let start = CHROME_NAMES.find(&format!("={language}\n"))? + language.len() + 2;
            let rest = &CHROME_NAMES[start..];
            Some(&rest[..rest.find("\n=").unwrap_or(rest.len())])
        };
        // (A language with a region has lines of its own, or those of the
        // language alone.)
        let names = of(locale).or_else(|| of(locale.split('-').next()?))?;
        let line = format!("{kind}{code} ");
        names.lines().find_map(|l| l.strip_prefix(&line))
    }

    fn opt<'a>(opts: &'a str, name: &str) -> Option<&'a str> {
        opts.split('\u{1}').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == name).then_some(v)
        })
    }

    fn int_opt(opts: &str, name: &str) -> Option<i32> {
        opt(opts, name).and_then(|v| v.parse().ok())
    }

    fn locale_with_ext(locale: &str, opts: &str) -> String {
        let cal = opt(opts, "cal");
        let nu = opt(opts, "nu");
        if cal.is_none() && nu.is_none() {
            return locale.to_owned();
        }
        let mut ext = String::new();
        if let Some(cal) = cal.filter(|c| !c.is_empty()) {
            ext.push_str("-ca-");
            ext.push_str(cal);
        }
        if let Some(nu) = nu.filter(|n| !n.is_empty()) {
            ext.push_str("-nu-");
            ext.push_str(nu);
        }
        if ext.is_empty() {
            return locale.to_owned();
        }
        match locale.find("-u-") {
            Some(i) => {
                let (head, tail) = locale.split_at(i);
                format!("{head}-u{ext}{}", &tail[2..])
            }
            None => format!("{locale}-u{ext}"),
        }
    }

    fn numbering_of(locale: &str) -> String {
        if let Some(v) = icu::locale_keyword(locale, "numbers") {
            return v;
        }
        let lang = locale.split(['-', '_']).next().unwrap_or("en");
        let sys = match lang {
            "ar" => "arab",
            "fa" => "arabext",
            "bn" => "beng",
            "hi" | "mr" | "ne" => "deva",
            "th" => "thai",
            "my" => "mymr",
            "km" => "khmr",
            "lo" => "laoo",
            "ta" => "taml",
            "te" => "telu",
            "kn" => "knda",
            "ml" => "mlym",
            "gu" => "gujr",
            "pa" => "guru",
            "or" => "orya",
            "si" => "sinh",
            "bo" | "dz" => "tibt",
            "mn" => "mong",
            _ => "latn",
        };
        sys.to_owned()
    }

    /// Build the JS array used for `formatRange` sharing: only collapse text
    /// dates (`Jan 1 – 3`), never numeric patterns.
    fn range_join(a: &str, b: &str) -> String {
        if a == b {
            return a.to_owned();
        }
        let ab: Vec<char> = a.chars().collect();
        let bb: Vec<char> = b.chars().collect();
        let mut p = 0;
        while p < ab.len() && p < bb.len() && ab[p] == bb[p] {
            p += 1;
        }
        let mut s = 0;
        while s < ab.len() - p && s < bb.len() - p && ab[ab.len() - 1 - s] == bb[bb.len() - 1 - s] {
            s += 1;
        }
        // Collapse only when the shared prefix/suffix is a whole run (ends or
        // starts with a separator), so numeric `12/11/2026` stays explicit.
        let prefix_ok = p > 0 && (ab[p - 1] == ' ' || ab[p - 1] == ',' || ab[p - 1] == '.');
        let suffix_ok = s > 0 && (ab[ab.len() - s] == ' ' || ab[ab.len() - s] == ',');
        if !prefix_ok {
            return format!("{a} – {b}");
        }
        let left: String = ab[..p].iter().collect();
        let mid_a: String = ab[p..ab.len() - s].iter().collect();
        let mid_b: String = bb[p..bb.len() - s].iter().collect();
        let right: String = ab[ab.len() - s..].iter().collect();
        if s == 0 {
            // `Jan 1` / `Jan 3` shares only the month: `Jan 1 – 3`.
            return format!("{left}{mid_a} – {mid_b}");
        }
        if !suffix_ok {
            return format!("{a} – {b}");
        }
        format!("{left}{mid_a} – {mid_b}{right}")
    }

    /// The name script gets for the time zone `tz` and the one ICU knows it by.
    fn time_zone(tz: &str) -> Option<(String, String)> {
        if tz.starts_with(['+', '-']) {
            // An offset: `+05`, `+0530` or `+05:30`.
            let digits: String = tz[1..].chars().filter(|&c| c != ':').collect();
            let shaped = matches!((tz.len(), tz.find(':')), (3 | 5, None) | (6, Some(3)));
            if !shaped || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let (hours, minutes) = digits.split_at(2);
            let minutes = if minutes.is_empty() { "00" } else { minutes };
            if hours > "23" || minutes > "59" {
                return None;
            }
            let sign = if hours == "00" && minutes == "00" {
                "+"
            } else {
                &tz[..1]
            };
            let name = format!("{sign}{hours}:{minutes}");
            let used = format!("GMT{name}");
            return Some((name, used));
        }
        // Names newer than the data of Windows, and what they are there.
        // (Ürümqi and Juárez: a zone with the same clock today.)
        const NEWER: [(&str, &str, &str); 4] = [
            (
                "America/Ciudad_Juarez",
                "America/Ciudad_Juarez",
                "America/Denver",
            ),
            ("Europe/Kyiv", "Europe/Kiev", "Europe/Kiev"),
            ("Asia/Urumqi", "Asia/Urumqi", "Asia/Thimphu"),
            ("Asia/Kashgar", "Asia/Urumqi", "Asia/Thimphu"),
        ];
        // (ICU takes any `GMT+3` for one of its own; the standard knows none.)
        if tz.contains(['+', '-']) && !tz.contains('/') {
            return None;
        }
        if let Some(name) = icu::canonical_time_zone(tz) {
            return Some(match name.as_str() {
                "Etc/UTC" | "Etc/GMT" | "UTC" | "GMT" => ("UTC".to_owned(), "UTC".to_owned()),
                "Etc/Unknown" => return None,
                _ => (name.clone(), name),
            });
        }
        let (_, name, used) = NEWER.iter().find(|z| z.0.eq_ignore_ascii_case(tz))?;
        Some(((*name).to_owned(), (*used).to_owned()))
    }

    pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
        let n = crate::natives::private_object(ctx)?;
        macro_rules! def {
            ($name:literal, || -> $ret:ty $body:block) => {
                n.set(
                    $name,
                    Function::new(ctx.clone(), move || -> $ret { $body })?,
                )?;
            };
            ($name:literal, || $body:expr) => {
                n.set($name, Function::new(ctx.clone(), move || $body)?)?;
            };
            ($name:literal, |$($arg:ident : $ty:ty),*| -> $ret:ty $body:block) => {
                n.set(
                    $name,
                    Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?,
                )?;
            };
            ($name:literal, |$($arg:ident : $ty:ty),*| $body:expr) => {
                n.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| $body)?)?;
            };
        }

        def!("backend", || -> String { "icu".to_owned() });
        def!("defaultLocale", || -> String { ui_language() });
        def!("defaultTimeZone", || -> String { icu::default_time_zone() });

        def!("date", |ctx: Ctx<'js>,
                      locale: String,
                      opts: String,
                      ms: f64|
         -> Result<String> {
            CACHE.with(|c| c.borrow_mut().date(&ctx, &locale, &opts, ms))
        });
        def!("dateParts", |ctx: Ctx<'js>,
                           locale: String,
                           opts: String,
                           ms: f64|
         -> Result<Vec<String>> {
            CACHE.with(|c| c.borrow_mut().date_parts(&ctx, &locale, &opts, ms))
        });
        def!("dateRange", |ctx: Ctx<'js>,
                           locale: String,
                           opts: String,
                           a: f64,
                           b: f64|
         -> Result<String> {
            CACHE.with(|c| c.borrow_mut().date_range(&ctx, &locale, &opts, a, b))
        });
        def!("dateResolved", |ctx: Ctx<'js>,
                              locale: String,
                              opts: String|
         -> Result<Vec<String>> {
            CACHE.with(|c| c.borrow_mut().date_resolved(&ctx, &locale, &opts))
        });
        def!("num", |ctx: Ctx<'js>,
                     locale: String,
                     opts: String,
                     n: f64|
         -> Result<String> {
            CACHE.with(|c| c.borrow_mut().num(&ctx, &locale, &opts, n))
        });
        def!("numDecimal", |ctx: Ctx<'js>,
                            locale: String,
                            opts: String,
                            decimal: String|
         -> Result<String> {
            CACHE.with(|c| c.borrow_mut().num_decimal(&ctx, &locale, &opts, &decimal))
        });
        def!("numParts", |ctx: Ctx<'js>,
                          locale: String,
                          opts: String,
                          n: f64|
         -> Result<Vec<String>> {
            CACHE.with(|c| c.borrow_mut().num_parts(&ctx, &locale, &opts, n))
        });
        def!("numRange", |ctx: Ctx<'js>,
                          locale: String,
                          opts: String,
                          a: f64,
                          b: f64|
         -> Result<String> {
            CACHE.with(|c| c.borrow_mut().num_range(&ctx, &locale, &opts, a, b))
        });
        def!("numResolved", |ctx: Ctx<'js>,
                             locale: String,
                             opts: String|
         -> Result<Vec<String>> {
            CACHE.with(|c| c.borrow_mut().num_resolved(&ctx, &locale, &opts))
        });
        def!("compare", |ctx: Ctx<'js>,
                         locale: String,
                         opts: String,
                         a: String,
                         b: String|
         -> Result<i32> {
            CACHE.with(|c| c.borrow_mut().compare(&ctx, &locale, &opts, &a, &b))
        });
        def!("collId", |locale: String, opts: String| -> i32 {
            CACHE.with(|c| c.borrow_mut().coll_id(&locale, &opts))
        });
        def!("collCompare", |ctx: Ctx<'js>,
                             id: i32,
                             a: String,
                             b: String|
         -> Result<i32> {
            CACHE.with(|c| c.borrow().coll_compare(&ctx, id, &a, &b))
        });
        n.set("asciiCompare", fast::ascii_compare_function(ctx)?)?;
        def!("collResolved", |ctx: Ctx<'js>,
                              locale: String,
                              opts: String|
         -> Result<Vec<String>> {
            CACHE.with(|c| c.borrow_mut().coll_resolved(&ctx, &locale, &opts))
        });
        def!("plural", |ctx: Ctx<'js>,
                        locale: String,
                        opts: String,
                        n: f64|
         -> Result<String> {
            CACHE.with(|c| c.borrow_mut().plural(&ctx, &locale, &opts, n))
        });
        def!("unitAround", |locale: String,
                            unit: String,
                            width: String,
                            n: f64|
         -> Vec<String> {
            icu::unit_around(&locale, &unit, &width, n).map_or(Vec::new(), Vec::from)
        });
        def!("pluralCategories", |ctx: Ctx<'js>,
                                  locale: String,
                                  opts: String|
         -> Result<Vec<String>> {
            CACHE.with(|c| c.borrow_mut().plural_categories(&ctx, &locale, &opts))
        });
        def!("relative", |ctx: Ctx<'js>,
                          locale: String,
                          opts: String,
                          n: f64,
                          unit: String|
         -> Result<String> {
            CACHE.with(|c| c.borrow_mut().relative(&ctx, &locale, &opts, n, &unit))
        });
        def!("relativeParts", |ctx: Ctx<'js>,
                               locale: String,
                               opts: String,
                               n: f64,
                               unit: String|
         -> Result<Vec<String>> {
            CACHE.with(|c| {
                c.borrow_mut()
                    .relative_parts(&ctx, &locale, &opts, n, &unit)
            })
        });
        def!("list", |ctx: Ctx<'js>,
                      locale: String,
                      opts: String,
                      items: Vec<String>|
         -> Result<String> {
            CACHE.with(|c| c.borrow_mut().list(&ctx, &locale, &opts, items))
        });
        def!("listParts", |ctx: Ctx<'js>,
                           locale: String,
                           opts: String,
                           items: Vec<String>|
         -> Result<Vec<String>> {
            CACHE.with(|c| c.borrow_mut().list_parts(&ctx, &locale, &opts, items))
        });
        def!("display", |ctx: Ctx<'js>,
                         locale: String,
                         opts: String,
                         code: String|
         -> Result<Option<String>> {
            CACHE.with(|c| c.borrow_mut().display(&ctx, &locale, &opts, &code))
        });
        def!("segment", |ctx: Ctx<'js>,
                         locale: String,
                         granularity: String,
                         input: String|
         -> Result<Vec<String>> {
            CACHE.with(|c| c.borrow_mut().segment(&ctx, &locale, &granularity, &input))
        });
        def!(
            "timeZone",
            |tz: String| -> crate::natives::Nullable<Vec<String>> {
                crate::natives::Nullable(time_zone(&tz).map(|(name, used)| vec![name, used]))
            }
        );
        def!("canonicalize", |ctx: Ctx<'js>,
                              tags: Vec<String>|
         -> Result<Vec<String>> {
            let mut out = Vec::with_capacity(tags.len());
            for t in tags {
                match icu::canonicalize(&t) {
                    Ok(tag) => out.push(tag),
                    Err(_) => {
                        return Err(Exception::throw_range(
                            &ctx,
                            "Incorrect locale information provided",
                        ));
                    }
                }
            }
            Ok(out)
        });
        def!("locale", |ctx: Ctx<'js>,
                        tag: String,
                        mode: String|
         -> Result<Vec<String>> {
            icu::locale_info(&tag, &mode)
                .map_err(|_| Exception::throw_range(&ctx, "Incorrect locale information provided"))
        });
        def!("supportedValues", |ctx: Ctx<'js>,
                                 key: String,
                                 locale: String|
         -> Result<Vec<String>> {
            icu::supported_values(&key, &locale)
                .map_err(|_| Exception::throw_message(&ctx, "ICU enumeration failed"))
        });
        def!("caseMap", |ctx: Ctx<'js>,
                         locale: String,
                         upper: bool,
                         text: String|
         -> Result<String> {
            icu::case_map(&locale, upper, &text).map_err(|e| Exception::throw_message(&ctx, &e))
        });
        def!("rangeJoin", |a: String, b: String| -> String {
            range_join(&a, &b)
        });
        def!("opt", |opts: String, name: String| -> Option<String> {
            opt(&opts, &name).map(str::to_owned)
        });
        Ok(n)
    }

    /// The ICU C API, all of it. Every function below is called only with
    /// objects created by this module, on the JS thread that owns them; the
    /// wrappers close exactly what they open.
    #[allow(unsafe_code, clippy::too_many_arguments)]
    mod icu {
        use std::ffi::{CStr, c_void};
        use std::os::raw::c_char;

        type UChar = u16;
        type UErrorCode = i32;
        type UBool = i8;
        type UDate = f64;

        const U_ZERO_ERROR: UErrorCode = 0;
        const U_BUFFER_OVERFLOW_ERROR: UErrorCode = 15;

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct UFieldPosition {
            field: i32,
            begin: i32,
            end: i32,
        }

        #[link(name = "icu", kind = "raw-dylib")]
        unsafe extern "C" {
            fn u_errorName(code: UErrorCode) -> *const c_char;
            fn u_getVersion(version: *mut u8);

            fn udatpg_open(locale: *const c_char, status: *mut UErrorCode) -> *mut c_void;
            fn udatpg_close(p: *mut c_void);
            fn udatpg_getBestPattern(
                p: *mut c_void,
                skeleton: *const UChar,
                skeleton_len: i32,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;

            fn unumf_openForSkeletonAndLocale(
                skeleton: *const UChar,
                skeleton_len: i32,
                locale: *const c_char,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn unumf_close(p: *mut c_void);
            fn unumf_openResult(status: *mut UErrorCode) -> *mut c_void;
            fn unumf_closeResult(p: *mut c_void);
            fn unumf_formatDouble(
                p: *mut c_void,
                value: f64,
                result: *mut c_void,
                status: *mut UErrorCode,
            );
            fn unumf_resultToString(
                p: *mut c_void,
                buffer: *mut UChar,
                len: i32,
                status: *mut UErrorCode,
            ) -> i32;

            fn udat_open(
                time_style: i32,
                date_style: i32,
                locale: *const c_char,
                tz: *const UChar,
                tz_len: i32,
                pattern: *const UChar,
                pattern_len: i32,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn udat_close(p: *mut c_void);
            fn udat_format(
                p: *mut c_void,
                date: UDate,
                result: *mut UChar,
                result_len: i32,
                pos: *mut UFieldPosition,
                status: *mut UErrorCode,
            ) -> i32;
            fn udat_formatForFields(
                p: *mut c_void,
                date: UDate,
                result: *mut UChar,
                result_len: i32,
                fpositer: *mut c_void,
                status: *mut UErrorCode,
            ) -> i32;
            fn udat_toPattern(
                p: *mut c_void,
                localized: UBool,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn udat_getCalendar(p: *mut c_void) -> *mut c_void;

            fn ucal_getType(cal: *mut c_void, status: *mut UErrorCode) -> *const c_char;
            fn ucal_getTimeZoneID(
                cal: *mut c_void,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn ucal_getDefaultTimeZone(
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn ucal_getCanonicalTimeZoneID(
                id: *const UChar,
                id_len: i32,
                result: *mut UChar,
                result_len: i32,
                is_system_id: *mut UBool,
                status: *mut UErrorCode,
            ) -> i32;
            fn ucal_open(
                tz: *const UChar,
                tz_len: i32,
                locale: *const c_char,
                cal_type: i32,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn ucal_close(p: *mut c_void);
            fn ucal_getAttribute(cal: *mut c_void, attr: i32) -> i32;
            fn ucal_isWeekend(cal: *mut c_void, date: UDate, status: *mut UErrorCode) -> UBool;
            fn ucal_getKeywordValuesForLocale(
                key: *const c_char,
                locale: *const c_char,
                commonly_used: UBool,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn ucol_getKeywordValuesForLocale(
                key: *const c_char,
                locale: *const c_char,
                commonly_used: UBool,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn ucal_openTimeZones(status: *mut UErrorCode) -> *mut c_void;
            fn ucal_setMillis(cal: *mut c_void, date: UDate, status: *mut UErrorCode);
            fn ucal_get(cal: *const c_void, field: i32, status: *mut UErrorCode) -> i32;
            fn ucal_getTimeZoneTransitionDate(
                cal: *const c_void,
                kind: i32,
                transition: *mut UDate,
                status: *mut UErrorCode,
            ) -> UBool;
            fn ucal_getTimeZoneDisplayName(
                cal: *const c_void,
                kind: i32,
                locale: *const c_char,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;

            fn ufieldpositer_open(status: *mut UErrorCode) -> *mut c_void;
            fn ufieldpositer_close(p: *mut c_void);
            fn ufieldpositer_next(p: *mut c_void, begin: *mut i32, end: *mut i32) -> i32;

            fn unum_open(
                style: i32,
                pattern: *const UChar,
                pattern_len: i32,
                locale: *const c_char,
                parse_err: *mut c_void,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn unum_close(p: *mut c_void);
            fn unum_setAttribute(p: *mut c_void, attr: i32, value: i32);
            fn unum_getAttribute(p: *mut c_void, attr: i32) -> i32;
            fn unum_setTextAttribute(
                p: *mut c_void,
                attr: i32,
                value: *const UChar,
                value_len: i32,
                status: *mut UErrorCode,
            );
            fn unum_formatDouble(
                p: *mut c_void,
                value: f64,
                result: *mut UChar,
                result_len: i32,
                pos: *mut UFieldPosition,
                status: *mut UErrorCode,
            ) -> i32;
            fn unum_formatDoubleForFields(
                p: *mut c_void,
                value: f64,
                result: *mut UChar,
                result_len: i32,
                fpositer: *mut c_void,
                status: *mut UErrorCode,
            ) -> i32;
            fn unum_formatDecimal(
                p: *mut c_void,
                value: *const c_char,
                value_len: i32,
                result: *mut UChar,
                result_len: i32,
                pos: *mut UFieldPosition,
                status: *mut UErrorCode,
            ) -> i32;

            fn ucol_open(locale: *const c_char, status: *mut UErrorCode) -> *mut c_void;
            fn ucol_close(p: *mut c_void);
            fn ucol_setAttribute(p: *mut c_void, attr: i32, value: i32, status: *mut UErrorCode);
            fn ucol_strcollUTF8(
                p: *mut c_void,
                a: *const c_char,
                a_len: i32,
                b: *const c_char,
                b_len: i32,
                status: *mut UErrorCode,
            ) -> i32;

            fn uplrules_openForType(
                locale: *const c_char,
                plural_type: i32,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn uplrules_close(p: *mut c_void);
            fn uplrules_select(
                p: *mut c_void,
                number: f64,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uplrules_getKeywords(p: *mut c_void, status: *mut UErrorCode) -> *mut c_void;

            fn ureldatefmt_open(
                locale: *const c_char,
                nf: *mut c_void,
                style: i32,
                capitalization: i32,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn ureldatefmt_close(p: *mut c_void);
            fn ureldatefmt_format(
                p: *mut c_void,
                offset: f64,
                unit: i32,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn ureldatefmt_formatNumeric(
                p: *mut c_void,
                offset: f64,
                unit: i32,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;

            fn ulistfmt_openForType(
                locale: *const c_char,
                list_type: i32,
                width: i32,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn ulistfmt_close(p: *mut c_void);
            fn ulistfmt_format(
                p: *mut c_void,
                strings: *const *const UChar,
                lengths: *const i32,
                count: i32,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;

            fn uldn_openForContext(
                locale: *const c_char,
                contexts: *mut i32,
                count: i32,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn uldn_close(p: *mut c_void);
            fn uldn_languageDisplayName(
                p: *mut c_void,
                lang: *const c_char,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uldn_regionDisplayName(
                p: *mut c_void,
                region: *const c_char,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uldn_scriptDisplayName(
                p: *mut c_void,
                script: *const c_char,
                result: *mut UChar,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;

            fn ucurr_getName(
                currency: *const UChar,
                locale: *const c_char,
                style: i32,
                choice: *mut UBool,
                len: *mut i32,
                status: *mut UErrorCode,
            ) -> *const UChar;
            fn ucurr_openISOCurrencies(kind: i32, status: *mut UErrorCode) -> *mut c_void;

            fn uenum_close(p: *mut c_void);
            fn uenum_next(
                p: *mut c_void,
                result_len: *mut i32,
                status: *mut UErrorCode,
            ) -> *const c_char;

            fn ubrk_open(
                kind: i32,
                locale: *const c_char,
                text: *const UChar,
                text_len: i32,
                status: *mut UErrorCode,
            ) -> *mut c_void;
            fn ubrk_close(p: *mut c_void);
            fn ubrk_setText(
                p: *mut c_void,
                text: *const UChar,
                text_len: i32,
                status: *mut UErrorCode,
            );
            fn ubrk_first(p: *mut c_void) -> i32;
            fn ubrk_next(p: *mut c_void) -> i32;
            fn ubrk_getRuleStatus(p: *mut c_void) -> i32;

            fn uloc_forLanguageTag(
                tag: *const c_char,
                parsed: *mut c_char,
                parsed_len: i32,
                parsed_len_out: *mut i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uloc_toLanguageTag(
                locale: *const c_char,
                result: *mut c_char,
                result_len: i32,
                strict: UBool,
                status: *mut UErrorCode,
            ) -> i32;
            fn uloc_addLikelySubtags(
                locale: *const c_char,
                result: *mut c_char,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uloc_minimizeSubtags(
                locale: *const c_char,
                result: *mut c_char,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uloc_getKeywordValue(
                locale: *const c_char,
                keyword: *const c_char,
                result: *mut c_char,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uloc_isRightToLeft(locale: *const c_char) -> UBool;
            fn uloc_getLanguage(
                locale: *const c_char,
                result: *mut c_char,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uloc_getScript(
                locale: *const c_char,
                result: *mut c_char,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;
            fn uloc_getCountry(
                locale: *const c_char,
                result: *mut c_char,
                result_len: i32,
                status: *mut UErrorCode,
            ) -> i32;

            fn u_strToUpper(
                dest: *mut UChar,
                dest_len: i32,
                src: *const UChar,
                src_len: i32,
                locale: *const c_char,
                status: *mut UErrorCode,
            ) -> i32;
            fn u_strToLower(
                dest: *mut UChar,
                dest_len: i32,
                src: *const UChar,
                src_len: i32,
                locale: *const c_char,
                status: *mut UErrorCode,
            ) -> i32;
        }

        // The Windows system ICU is ICU 68; expose the version only for
        // diagnostics (unused warnings are avoided by referencing it).
        #[allow(dead_code)]
        pub(super) fn version() -> (u8, u8) {
            let mut v = [0u8; 4];
            unsafe { u_getVersion(v.as_mut_ptr()) };
            (v[0], v[1])
        }

        fn err_name(code: UErrorCode) -> String {
            if code <= 0 {
                return "U_ZERO_ERROR".to_owned();
            }
            unsafe {
                let p = u_errorName(code);
                if p.is_null() {
                    return format!("ICU error {code}");
                }
                std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }

        fn ok(code: UErrorCode) -> Result<(), String> {
            if code <= 0 {
                Ok(())
            } else {
                Err(err_name(code))
            }
        }

        fn cs(s: &str) -> Result<std::ffi::CString, String> {
            std::ffi::CString::new(s).map_err(|_| "interior NUL in locale".to_owned())
        }

        fn utf16(s: &str) -> Vec<UChar> {
            s.encode_utf16().collect()
        }

        fn u16_string(buf: &[UChar], len: i32) -> String {
            if len < 0 {
                return String::new();
            }
            String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
        }

        fn c_string(p: *const c_char) -> String {
            if p.is_null() {
                return String::new();
            }
            unsafe { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() }
        }

        /// Growable UChar buffer for APIs that report the required length.
        struct Buf {
            data: Vec<UChar>,
        }

        impl Buf {
            fn new() -> Buf {
                Buf { data: vec![0; 256] }
            }

            fn as_mut(&mut self) -> (*mut UChar, i32) {
                (self.data.as_mut_ptr(), self.data.len() as i32)
            }

            fn grow(&mut self) {
                let n = self.data.len() * 2;
                self.data.resize(n, 0);
            }

            fn string(&self, len: i32) -> String {
                u16_string(&self.data, len)
            }
        }

        /// Run one of the "returns required length, `U_BUFFER_OVERFLOW_ERROR`
        /// when too small" APIs, growing the buffer until it fits.
        fn with_buf<F>(mut call: F) -> Result<String, String>
        where
            F: FnMut(*mut UChar, i32, *mut UErrorCode) -> i32,
        {
            let mut buf = Buf::new();
            loop {
                let mut e = U_ZERO_ERROR;
                let (ptr, len) = buf.as_mut();
                let n = call(ptr, len, &mut e);
                if e == U_BUFFER_OVERFLOW_ERROR || (e <= 0 && n > len) {
                    buf.grow();
                    continue;
                }
                ok(e)?;
                return Ok(buf.string(n));
            }
        }

        fn date_field_type(field: i32) -> Option<&'static str> {
            Some(match field {
                0 => "era",
                1 | 18 | 30 => "year",
                2 | 26 => "month",
                3 => "day",
                4 | 5 | 15 | 16 => "hour",
                6 => "minute",
                7 => "second",
                8 => "fractionalSecond",
                9 | 19 | 25 => "weekday",
                14 | 35 | 36 => "dayPeriod",
                17 | 23 | 24 | 29 | 31 | 32 | 33 => "timeZoneName",
                _ => return None,
            })
        }

        fn num_field_type(field: i32) -> Option<&'static str> {
            Some(match field {
                0 => "integer",
                1 => "fraction",
                2 => "decimal",
                3 => "exponentSeparator",
                4 => "exponentMinusSign",
                5 => "exponentInteger",
                6 => "group",
                7 => "currency",
                8 => "percentSign",
                9 => "perMille",
                10 => "minusSign",
                11 => "unit",
                12 => "compact",
                _ => return None,
            })
        }

        /// Turn the field iterator's (possibly overlapping) spans into a
        /// per-code-unit type map, then merge runs. Gaps become literals.
        fn map_parts(
            text: &str,
            spans: &[(i32, i32, i32)],
            map_type: impl Fn(i32) -> Option<&'static str>,
        ) -> Vec<(u8, String)> {
            let units: Vec<u16> = text.encode_utf16().collect();
            let mut names: Vec<u8> = vec![0; units.len()];
            let mut tags: Vec<(u8, &'static str)> = vec![(0, "")];
            // Specific spans first (group separator, sign, currency, …), then
            // the broad `integer` run, which fills only the remaining units.
            for integer_pass in [false, true] {
                for &(field, begin, end) in spans {
                    let Some(name) = map_type(field) else {
                        continue;
                    };
                    if (name == "integer") != integer_pass {
                        continue;
                    }
                    let b = (begin.max(0) as usize).min(units.len());
                    let e = (end.max(0) as usize).min(units.len());
                    if b >= e {
                        continue;
                    }
                    let id = match tags.iter().position(|(_, n)| *n == name) {
                        Some(i) => i as u8,
                        None => {
                            let id = tags.len() as u8;
                            tags.push((type_code(name), name));
                            id
                        }
                    };
                    for slot in &mut names[b..e] {
                        if *slot == 0 {
                            *slot = id;
                        }
                    }
                }
            }
            let mut out: Vec<(u8, String)> = Vec::new();
            let mut i = 0;
            while i < units.len() {
                let id = names[i];
                let mut j = i + 1;
                while j < units.len() && names[j] == id {
                    j += 1;
                }
                let piece = String::from_utf16_lossy(&units[i..j]);
                if id == 0 {
                    if let Some((0, v)) = out.last_mut() {
                        v.push_str(&piece);
                    } else {
                        out.push((0, piece));
                    }
                } else {
                    out.push((tags[id as usize].0, piece));
                }
                i = j;
            }
            out
        }

        fn type_code(name: &str) -> u8 {
            match name {
                "era" => 1,
                "year" => 2,
                "month" => 3,
                "day" => 4,
                "hour" => 5,
                "minute" => 6,
                "second" => 7,
                "fractionalSecond" => 8,
                "weekday" => 9,
                "dayPeriod" => 10,
                "timeZoneName" => 11,
                "integer" => 12,
                "fraction" => 13,
                "decimal" => 14,
                "exponentSeparator" => 15,
                "exponentMinusSign" => 16,
                "exponentInteger" => 17,
                "group" => 18,
                "currency" => 19,
                "percentSign" => 20,
                "perMille" => 21,
                "minusSign" => 22,
                "unit" => 23,
                "compact" => 24,
                _ => 0,
            }
        }

        // --- dates -----------------------------------------------------------
        pub(crate) struct DateFmt {
            fmt: *mut c_void,
            locale: String,
            calendar: String,
            numbering: String,
            time_zone: String,
            hour_cycle: Option<&'static str>,
        }

        impl Drop for DateFmt {
            fn drop(&mut self) {
                unsafe { udat_close(self.fmt) };
            }
        }

        fn style_code(v: &str) -> Option<i32> {
            Some(match v {
                "full" => 0,
                "long" => 1,
                "medium" => 2,
                "short" => 3,
                _ => return None,
            })
        }

        fn hour_char(hc: Option<&str>, digits: bool) -> (char, bool) {
            let c = match hc {
                Some("h11") => 'K',
                Some("h12") => 'h',
                Some("h23") => 'H',
                Some("h24") => 'k',
                _ => 'j',
            };
            (c, digits)
        }

        fn push_letter(skel: &mut String, c: char, n: usize) {
            for _ in 0..n.max(1) {
                skel.push(c);
            }
        }

        /// What stands before and after the digits of `n` in `unit`
        /// (`kilometer-per-hour`), `width` `short`, `full-name` or `narrow`.
        pub(super) fn unit_around(
            locale: &str,
            unit: &str,
            width: &str,
            n: f64,
        ) -> Option<[String; 2]> {
            let locale = std::ffi::CString::new(locale).ok()?;
            let skeleton = utf16(&format!("unit/{unit} unit-width-{width}"));
            let mut e = U_ZERO_ERROR;
            let mut out = Buf::new();
            let len = unsafe {
                let f = unumf_openForSkeletonAndLocale(
                    skeleton.as_ptr(),
                    skeleton.len() as i32,
                    locale.as_ptr(),
                    &mut e,
                );
                let result = unumf_openResult(&mut e);
                unumf_formatDouble(f, n.abs(), result, &mut e);
                let len = unumf_resultToString(
                    result,
                    out.data.as_mut_ptr(),
                    out.data.len() as i32,
                    &mut e,
                );
                unumf_closeResult(result);
                unumf_close(f);
                len
            };
            if e > 0 {
                return None;
            }
            let text = out.string(len);
            let first = text.find(char::is_numeric)?;
            let (last, c) = text.char_indices().rfind(|(_, c)| c.is_numeric())?;
            Some([
                text[..first].to_owned(),
                text[last + c.len_utf8()..].to_owned(),
            ])
        }

        /// `pattern` with an hour of `digits` digits.
        fn with_hour_digits(pattern: &str, digits: usize) -> String {
            let mut out = String::with_capacity(pattern.len() + 1);
            let (mut quoted, mut last) = (false, '\0');
            for c in pattern.chars() {
                quoted ^= c == '\'';
                let hour = !quoted && matches!(c, 'H' | 'h' | 'K' | 'k');
                if !hour {
                    out.push(c);
                } else if last != c {
                    out.extend(std::iter::repeat_n(c, digits));
                }
                last = c;
            }
            out
        }

        /// The locale's pattern for the fields of `skeleton`.
        fn best_pattern(locale: &CStr, skeleton: &str) -> Result<String, String> {
            let mut e = U_ZERO_ERROR;
            let pg = unsafe { udatpg_open(locale.as_ptr(), &mut e) };
            if pg.is_null() || e > 0 {
                return Err(format!(
                    "cannot open date pattern generator: {}",
                    err_name(e)
                ));
            }
            let sk = utf16(skeleton);
            let mut pat = Buf::new();
            let n = unsafe {
                udatpg_getBestPattern(
                    pg,
                    sk.as_ptr(),
                    sk.len() as i32,
                    pat.data.as_mut_ptr(),
                    pat.data.len() as i32,
                    &mut e,
                )
            };
            unsafe { udatpg_close(pg) };
            if e > 0 {
                return Err(format!("cannot generate date pattern: {}", err_name(e)));
            }
            Ok(pat.string(n))
        }

        fn with_pattern(
            locale: &CStr,
            tz: Option<&[u16]>,
            pattern: &str,
        ) -> Result<*mut c_void, String> {
            let pt = utf16(pattern);
            let mut e = U_ZERO_ERROR;
            let fmt = unsafe {
                udat_open(
                    -2,
                    -2,
                    locale.as_ptr(),
                    tz.map_or(std::ptr::null(), |v| v.as_ptr()),
                    tz.map_or(-1, |v| v.len() as i32),
                    pt.as_ptr(),
                    pt.len() as i32,
                    &mut e,
                )
            };
            if fmt.is_null() || e > 0 {
                return Err(format!("cannot open date formatter: {}", err_name(e)));
            }
            Ok(fmt)
        }

        fn pattern_of(fmt: *mut c_void) -> String {
            let mut buf = Buf::new();
            let mut e = U_ZERO_ERROR;
            let n = unsafe {
                udat_toPattern(fmt, 0, buf.data.as_mut_ptr(), buf.data.len() as i32, &mut e)
            };
            buf.string(n)
        }

        impl DateFmt {
            pub(crate) fn open(locale: &str, opts: &str) -> Result<DateFmt, String> {
                let composed = super::locale_with_ext(locale, opts);
                let cloc = cs(&composed)?;
                let tz = super::opt(opts, "tz").filter(|t| !t.is_empty());
                let tzu = tz.map(utf16);
                let ds = super::opt(opts, "ds").and_then(style_code);
                let ts = super::opt(opts, "ts").and_then(style_code);
                let hc = super::opt(opts, "hc");
                let mut e = U_ZERO_ERROR;
                let mut fmt;
                if ds.is_some() || ts.is_some() {
                    fmt = unsafe {
                        udat_open(
                            ts.unwrap_or(-1),
                            ds.unwrap_or(-1),
                            cloc.as_ptr(),
                            tzu.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                            tzu.as_ref().map_or(-1, |v| v.len() as i32),
                            std::ptr::null(),
                            -1,
                            &mut e,
                        )
                    };
                } else {
                    let mut skel = String::new();
                    if let Some(v) = super::opt(opts, "era") {
                        push_letter(
                            &mut skel,
                            'G',
                            match v {
                                "long" => 4,
                                "narrow" => 5,
                                _ => 1,
                            },
                        );
                    }
                    if let Some(v) = super::opt(opts, "y") {
                        push_letter(&mut skel, 'y', if v == "2-digit" { 2 } else { 1 });
                    }
                    if let Some(v) = super::opt(opts, "mo") {
                        push_letter(
                            &mut skel,
                            'M',
                            match v {
                                "2-digit" => 2,
                                "long" => 4,
                                "short" => 3,
                                "narrow" => 5,
                                _ => 1,
                            },
                        );
                    }
                    if let Some(v) = super::opt(opts, "d") {
                        push_letter(&mut skel, 'd', if v == "2-digit" { 2 } else { 1 });
                    }
                    if let Some(v) = super::opt(opts, "wd") {
                        push_letter(
                            &mut skel,
                            'E',
                            match v {
                                "long" => 4,
                                "narrow" => 5,
                                _ => 3,
                            },
                        );
                    }
                    if let Some(v) = super::opt(opts, "h") {
                        let (c, _) = hour_char(hc, v == "2-digit");
                        push_letter(&mut skel, c, if v == "2-digit" { 2 } else { 1 });
                    }
                    if let Some(v) = super::opt(opts, "mi") {
                        push_letter(&mut skel, 'm', if v == "2-digit" { 2 } else { 1 });
                    }
                    if let Some(v) = super::opt(opts, "s") {
                        push_letter(&mut skel, 's', if v == "2-digit" { 2 } else { 1 });
                    }
                    if let Some(v) = super::opt(opts, "fs") {
                        let digits: usize = v.parse().unwrap_or(3);
                        push_letter(&mut skel, 'S', digits);
                    }
                    if let Some(v) = super::opt(opts, "tzn") {
                        let chars = match v {
                            "long" | "longGeneric" => "zzzz",
                            "short" | "shortGeneric" => "z",
                            "shortOffset" => "O",
                            "longOffset" => "OOOO",
                            _ => "z",
                        };
                        skel.push_str(chars);
                    }
                    if skel.is_empty() {
                        skel.push_str("yMd");
                    }
                    let mut best = best_pattern(&cloc, &skel)?;
                    // The digits asked for, not the locale's (as Chrome).
                    let own = ["hd", "wd"].iter().any(|k| super::opt(opts, k).is_some());
                    match (super::opt(opts, "h"), super::opt(opts, "mi")) {
                        _ if own => {}
                        (Some("2-digit"), _) => best = with_hour_digits(&best, 2),
                        (Some("numeric"), Some("2-digit")) => best = with_hour_digits(&best, 1),
                        _ => {}
                    }
                    fmt = with_pattern(&cloc, tzu.as_deref(), &best)?;
                }
                if fmt.is_null() || e > 0 {
                    return Err(format!("cannot open date formatter: {}", err_name(e)));
                }
                let mut pattern = pattern_of(fmt);
                // A time style in another hour cycle than the locale's own.
                if ts.is_some()
                    && let Some(asked) = hc
                    && hour_cycle_of(&pattern).is_some_and(|own| own != asked)
                    && let Some(time) = time_part(&pattern)
                {
                    let mut skel = String::from(hour_char(hc, false).0);
                    skel.extend(pattern[time.clone()].chars().filter(|c| "msz".contains(*c)));
                    let best = best_pattern(&cloc, &skel);
                    if let Ok(new) = best {
                        pattern.replace_range(time, &new);
                        unsafe { udat_close(fmt) };
                        fmt = with_pattern(&cloc, tzu.as_deref(), &pattern)?;
                    }
                }
                let hour_cycle = hour_cycle_of(&pattern);
                let cal = unsafe { udat_getCalendar(fmt) };
                let calendar = unsafe {
                    let p = ucal_getType(cal, &mut e);
                    match c_string(p).as_str() {
                        "gregorian" => "gregory".to_owned(),
                        other => other.to_owned(),
                    }
                };
                let time_zone = unsafe {
                    let mut buf = Buf::new();
                    let mut e = U_ZERO_ERROR;
                    let n = ucal_getTimeZoneID(
                        cal,
                        buf.data.as_mut_ptr(),
                        buf.data.len() as i32,
                        &mut e,
                    );
                    buf.string(n)
                };
                let numbering = super::numbering_of(&composed);
                Ok(DateFmt {
                    fmt,
                    locale: locale.to_owned(),
                    calendar,
                    numbering,
                    time_zone,
                    hour_cycle,
                })
            }

            pub(super) fn format(&self, ms: f64) -> Result<String, String> {
                with_buf(|ptr, len, e| unsafe {
                    udat_format(self.fmt, ms, ptr, len, std::ptr::null_mut(), e)
                })
            }

            pub(super) fn parts(&self, ms: f64) -> Result<Vec<String>, String> {
                let mut e = U_ZERO_ERROR;
                let it = unsafe { ufieldpositer_open(&mut e) };
                if it.is_null() || e > 0 {
                    return Err(err_name(e));
                }
                let mut buf = Buf::new();
                let text;
                loop {
                    let mut e = U_ZERO_ERROR;
                    let n = unsafe {
                        udat_formatForFields(
                            self.fmt,
                            ms,
                            buf.data.as_mut_ptr(),
                            buf.data.len() as i32,
                            it,
                            &mut e,
                        )
                    };
                    if e == U_BUFFER_OVERFLOW_ERROR || n > buf.data.len() as i32 {
                        buf.grow();
                        continue;
                    }
                    if e > 0 {
                        unsafe { ufieldpositer_close(it) };
                        return Err(err_name(e));
                    }
                    text = buf.string(n);
                    break;
                }
                let mut spans = Vec::new();
                loop {
                    let (mut b, mut en) = (0i32, 0i32);
                    let field = unsafe { ufieldpositer_next(it, &mut b, &mut en) };
                    if field < 0 {
                        break;
                    }
                    spans.push((field, b, en));
                }
                unsafe { ufieldpositer_close(it) };
                let parts = map_parts(&text, &spans, date_field_type);
                let mut out = Vec::with_capacity(parts.len() * 2);
                for (code, piece) in parts {
                    out.push(type_name(code).to_owned());
                    out.push(piece);
                }
                Ok(out)
            }

            pub(super) fn range(&self, a: f64, b: f64) -> Result<String, String> {
                let sa = self.format(a)?;
                let sb = self.format(b)?;
                Ok(super::range_join(&sa, &sb))
            }

            pub(super) fn resolved(&self) -> Vec<String> {
                let mut v = vec![
                    "locale".to_owned(),
                    self.locale.clone(),
                    "calendar".to_owned(),
                    self.calendar.clone(),
                    "numberingSystem".to_owned(),
                    self.numbering.clone(),
                    "timeZone".to_owned(),
                    self.time_zone.clone(),
                ];
                if let Some(hc) = self.hour_cycle {
                    v.push("hourCycle".to_owned());
                    v.push(hc.to_owned());
                }
                v
            }
        }

        /// Where the time stands in a date pattern (day period included).
        fn time_part(pattern: &str) -> Option<std::ops::Range<usize>> {
            let mut quote = false;
            let mut fields = pattern.char_indices().filter(|&(_, c)| {
                quote ^= c == '\'';
                !quote && "hHkKaBbmsSz".contains(c)
            });
            let start = fields.next()?.0;
            // (Every one of these letters is one byte long.)
            Some(start..fields.last()?.0 + 1)
        }

        fn hour_cycle_of(pattern: &str) -> Option<&'static str> {
            let mut quote = false;
            for c in pattern.chars() {
                if c == '\'' {
                    quote = !quote;
                    continue;
                }
                if quote {
                    continue;
                }
                match c {
                    'h' => return Some("h12"),
                    'K' => return Some("h11"),
                    'H' => return Some("h23"),
                    'k' => return Some("h24"),
                    _ => {}
                }
            }
            None
        }

        fn type_name(code: u8) -> &'static str {
            match code {
                1 => "era",
                2 => "year",
                3 => "month",
                4 => "day",
                5 => "hour",
                6 => "minute",
                7 => "second",
                8 => "fractionalSecond",
                9 => "weekday",
                10 => "dayPeriod",
                11 => "timeZoneName",
                12 => "integer",
                13 => "fraction",
                14 => "decimal",
                15 => "exponentSeparator",
                16 => "exponentMinusSign",
                17 => "exponentInteger",
                18 => "group",
                19 => "currency",
                20 => "percentSign",
                21 => "perMille",
                22 => "minusSign",
                23 => "unit",
                24 => "compact",
                _ => "literal",
            }
        }

        // --- numbers ---------------------------------------------------------
        pub(crate) struct NumFmt {
            fmt: *mut c_void,
            locale: String,
            numbering: String,
            style: String,
            notation: String,
            compact: String,
            sign: String,
            rounding: String,
            currency: String,
            currency_display: String,
            currency_sign: String,
            min_frac: i32,
            max_frac: i32,
            min_sig: Option<i32>,
            max_sig: Option<i32>,
            grouping: String,
        }

        const UNUM_GROUPING_USED: i32 = 1;
        const UNUM_MIN_INTEGER_DIGITS: i32 = 4;
        const UNUM_MAX_FRACTION_DIGITS: i32 = 6;
        const UNUM_MIN_FRACTION_DIGITS: i32 = 7;
        const UNUM_ROUNDING_MODE: i32 = 11;
        const UNUM_SIGNIFICANT_DIGITS_USED: i32 = 16;
        const UNUM_MIN_SIGNIFICANT_DIGITS: i32 = 17;
        const UNUM_MAX_SIGNIFICANT_DIGITS: i32 = 18;
        const UNUM_SIGN_ALWAYS_SHOWN: i32 = 0x1004;
        const UNUM_CURRENCY_CODE: i32 = 5;

        impl Drop for NumFmt {
            fn drop(&mut self) {
                unsafe { unum_close(self.fmt) };
            }
        }

        fn rounding_code(v: &str) -> i32 {
            match v {
                "ceil" => 0,
                "floor" => 1,
                "trunc" => 2,
                "expand" => 3,
                "halfEven" => 4,
                "halfTrunc" => 5,
                _ => 6, // halfExpand
            }
        }

        impl NumFmt {
            pub(crate) fn open(locale: &str, opts: &str) -> Result<NumFmt, String> {
                let style = super::opt(opts, "style").unwrap_or("decimal").to_owned();
                let notation = super::opt(opts, "notation")
                    .unwrap_or("standard")
                    .to_owned();
                let compact = super::opt(opts, "compact").unwrap_or("short").to_owned();
                let currency = super::opt(opts, "currency").unwrap_or("").to_owned();
                let currency_display = super::opt(opts, "currencyDisplay")
                    .unwrap_or("symbol")
                    .to_owned();
                let currency_sign = super::opt(opts, "currencySign")
                    .unwrap_or("standard")
                    .to_owned();
                let sign = super::opt(opts, "sign").unwrap_or("auto").to_owned();
                let rounding = super::opt(opts, "rounding")
                    .unwrap_or("halfExpand")
                    .to_owned();
                let composed = super::locale_with_ext(locale, opts);
                let cloc = cs(&composed)?;
                let mut e = U_ZERO_ERROR;
                let fmt;
                let engineering = notation == "engineering";
                if notation == "compact" {
                    let s = if compact == "long" { 15 } else { 14 };
                    fmt = unsafe {
                        unum_open(
                            s,
                            std::ptr::null(),
                            0,
                            cloc.as_ptr(),
                            std::ptr::null_mut(),
                            &mut e,
                        )
                    };
                } else if notation == "scientific" || engineering {
                    if engineering {
                        let pat = utf16("##0.###E0");
                        fmt = unsafe {
                            unum_open(
                                0,
                                pat.as_ptr(),
                                pat.len() as i32,
                                cloc.as_ptr(),
                                std::ptr::null_mut(),
                                &mut e,
                            )
                        };
                    } else {
                        fmt = unsafe {
                            unum_open(
                                4,
                                std::ptr::null(),
                                0,
                                cloc.as_ptr(),
                                std::ptr::null_mut(),
                                &mut e,
                            )
                        };
                    }
                } else {
                    let s = match style.as_str() {
                        "currency" => {
                            if currency_sign == "accounting" {
                                12
                            } else if currency_display == "code" {
                                10
                            } else if currency_display == "name" {
                                11
                            } else {
                                16
                            }
                        }
                        "percent" => 3,
                        _ => 1,
                    };
                    fmt = unsafe {
                        unum_open(
                            s,
                            std::ptr::null(),
                            0,
                            cloc.as_ptr(),
                            std::ptr::null_mut(),
                            &mut e,
                        )
                    };
                }
                if fmt.is_null() || e > 0 {
                    return Err(format!("cannot open number formatter: {}", err_name(e)));
                }
                let mut min_frac = -1;
                let mut max_frac = -1;
                let mut min_int = -1;
                let mut min_sig = None;
                let mut max_sig = None;
                let mut grouping = super::opt(opts, "grouping").unwrap_or("auto").to_owned();
                let mut min_frac_set = super::int_opt(opts, "minFrac");
                let mut max_frac_set = super::int_opt(opts, "maxFrac");
                if notation == "scientific" || engineering {
                    // ECMA defaults scientific mantissas to three fraction
                    // digits (`1.235E4`), not ICU's six significant digits.
                    min_frac_set = min_frac_set.or(Some(0));
                    max_frac_set = max_frac_set.or(Some(3));
                }
                if let Some(v) = min_frac_set {
                    min_frac = v;
                }
                if let Some(v) = max_frac_set {
                    max_frac = v;
                }
                if let Some(v) = super::int_opt(opts, "minInt") {
                    min_int = v;
                }
                if let Some(v) = super::int_opt(opts, "minSig") {
                    min_sig = Some(v);
                }
                if let Some(v) = super::int_opt(opts, "maxSig") {
                    max_sig = Some(v);
                }
                unsafe {
                    if style == "currency" && !currency.is_empty() {
                        let cur = utf16(&currency);
                        unum_setTextAttribute(
                            fmt,
                            UNUM_CURRENCY_CODE,
                            cur.as_ptr(),
                            cur.len() as i32,
                            &mut e,
                        );
                    }
                    if min_int >= 0 {
                        unum_setAttribute(fmt, UNUM_MIN_INTEGER_DIGITS, min_int);
                    }
                    if min_frac >= 0 {
                        unum_setAttribute(fmt, UNUM_MIN_FRACTION_DIGITS, min_frac);
                    }
                    if max_frac >= 0 && max_sig.is_none() {
                        // Engineering adjusts the mantissa digit budget per
                        // value below (`format_with`).
                        unum_setAttribute(fmt, UNUM_MAX_FRACTION_DIGITS, max_frac);
                    }
                    if min_sig.is_some() || max_sig.is_some() {
                        unum_setAttribute(fmt, UNUM_SIGNIFICANT_DIGITS_USED, 1);
                        unum_setAttribute(fmt, UNUM_MIN_SIGNIFICANT_DIGITS, min_sig.unwrap_or(1));
                        unum_setAttribute(fmt, UNUM_MAX_SIGNIFICANT_DIGITS, max_sig.unwrap_or(21));
                    }
                    if grouping == "false" || grouping == "0" {
                        unum_setAttribute(fmt, UNUM_GROUPING_USED, 0);
                        grouping = "false".to_owned();
                    } else if grouping == "true" || grouping == "1" {
                        unum_setAttribute(fmt, UNUM_GROUPING_USED, 1);
                        grouping = "true".to_owned();
                    } else {
                        grouping = "auto".to_owned();
                    }
                    unum_setAttribute(fmt, UNUM_ROUNDING_MODE, rounding_code(&rounding));
                    if sign == "always" {
                        unum_setAttribute(fmt, UNUM_SIGN_ALWAYS_SHOWN, 1);
                    }
                }
                Ok(NumFmt {
                    fmt,
                    locale: locale.to_owned(),
                    numbering: super::numbering_of(&composed),
                    style,
                    notation,
                    compact,
                    sign,
                    rounding,
                    currency,
                    currency_display,
                    currency_sign,
                    min_frac,
                    max_frac,
                    min_sig,
                    max_sig,
                    grouping,
                })
            }

            fn prepare(&self, value: f64) -> f64 {
                let mut v = value;
                if self.sign == "never" {
                    v = v.abs();
                }
                unsafe {
                    if self.sign == "exceptZero" {
                        unum_setAttribute(self.fmt, UNUM_SIGN_ALWAYS_SHOWN, i32::from(v != 0.0));
                    }
                    if self.notation == "engineering" && self.max_sig.is_none() {
                        let digits = if v == 0.0 || !v.is_finite() {
                            0
                        } else {
                            let l = v.abs().log10().floor() as i32;
                            ((l % 3) + 3) % 3
                        };
                        let mf = if self.max_frac >= 0 { self.max_frac } else { 3 };
                        unum_setAttribute(self.fmt, UNUM_MAX_FRACTION_DIGITS, mf + digits);
                    }
                }
                v
            }

            pub(super) fn format(&self, value: f64) -> Result<String, String> {
                let v = self.prepare(value);
                let s = with_buf(|ptr, len, e| unsafe {
                    unum_formatDouble(self.fmt, v, ptr, len, std::ptr::null_mut(), e)
                })?;
                Ok(s)
            }

            pub(super) fn format_decimal(&self, decimal: &str) -> Result<String, String> {
                let mut text = decimal;
                let negative = text.starts_with('-');
                if self.sign == "never" && negative {
                    text = &text[1..];
                }
                unsafe {
                    if self.sign == "exceptZero" {
                        unum_setAttribute(
                            self.fmt,
                            UNUM_SIGN_ALWAYS_SHOWN,
                            i32::from(!negative && text != "0"),
                        );
                    }
                }
                let c = cs(text)?;
                with_buf(|ptr, len, e| unsafe {
                    unum_formatDecimal(
                        self.fmt,
                        c.as_ptr(),
                        text.len() as i32,
                        ptr,
                        len,
                        std::ptr::null_mut(),
                        e,
                    )
                })
            }

            pub(super) fn parts(&self, value: f64) -> Result<Vec<String>, String> {
                let v = self.prepare(value);
                let mut e = U_ZERO_ERROR;
                let it = unsafe { ufieldpositer_open(&mut e) };
                if it.is_null() || e > 0 {
                    return Err(err_name(e));
                }
                let mut buf = Buf::new();
                let text;
                loop {
                    let mut e = U_ZERO_ERROR;
                    let n = unsafe {
                        unum_formatDoubleForFields(
                            self.fmt,
                            v,
                            buf.data.as_mut_ptr(),
                            buf.data.len() as i32,
                            it,
                            &mut e,
                        )
                    };
                    if e == U_BUFFER_OVERFLOW_ERROR || n > buf.data.len() as i32 {
                        buf.grow();
                        continue;
                    }
                    if e > 0 {
                        unsafe { ufieldpositer_close(it) };
                        return Err(err_name(e));
                    }
                    text = buf.string(n);
                    break;
                }
                let mut spans = Vec::new();
                loop {
                    let (mut b, mut en) = (0i32, 0i32);
                    let field = unsafe { ufieldpositer_next(it, &mut b, &mut en) };
                    if field < 0 {
                        break;
                    }
                    spans.push((field, b, en));
                }
                unsafe { ufieldpositer_close(it) };
                let parts = map_parts(&text, &spans, num_field_type);
                let mut out = Vec::with_capacity(parts.len() * 2);
                for (code, piece) in parts {
                    let name = if code == 22 && piece == "+" {
                        "plusSign"
                    } else {
                        type_name(code)
                    };
                    out.push(name.to_owned());
                    out.push(piece);
                }
                if out.is_empty() {
                    let name = if text == "NaN" {
                        "nan"
                    } else if text.contains('∞') {
                        "infinity"
                    } else {
                        "integer"
                    };
                    out.push(name.to_owned());
                    out.push(text);
                }
                Ok(out)
            }

            pub(super) fn resolved(&self) -> Vec<String> {
                let mut v = vec![
                    "locale".to_owned(),
                    self.locale.clone(),
                    "numberingSystem".to_owned(),
                    self.numbering.clone(),
                    "style".to_owned(),
                    self.style.clone(),
                    "notation".to_owned(),
                    self.notation.clone(),
                    "signDisplay".to_owned(),
                    self.sign.clone(),
                    "roundingMode".to_owned(),
                    self.rounding.clone(),
                    "useGrouping".to_owned(),
                    self.grouping.clone(),
                ];
                if self.style == "currency" && !self.currency.is_empty() {
                    v.push("currency".to_owned());
                    v.push(self.currency.clone());
                    v.push("currencyDisplay".to_owned());
                    v.push(self.currency_display.clone());
                    v.push("currencySign".to_owned());
                    v.push(self.currency_sign.clone());
                }
                if self.notation == "compact" {
                    v.push("compactDisplay".to_owned());
                    v.push(self.compact.clone());
                }
                let (min_int, min_frac, max_frac) = unsafe {
                    (
                        unum_getAttribute(self.fmt, UNUM_MIN_INTEGER_DIGITS),
                        unum_getAttribute(self.fmt, UNUM_MIN_FRACTION_DIGITS),
                        unum_getAttribute(self.fmt, UNUM_MAX_FRACTION_DIGITS),
                    )
                };
                let report_min_frac = if self.min_frac >= 0 {
                    self.min_frac
                } else {
                    min_frac.max(0)
                };
                let report_max_frac = if self.max_frac >= 0 {
                    self.max_frac
                } else {
                    max_frac.max(0)
                };
                v.push("minimumIntegerDigits".to_owned());
                v.push(min_int.max(1).to_string());
                v.push("minimumFractionDigits".to_owned());
                v.push(report_min_frac.to_string());
                v.push("maximumFractionDigits".to_owned());
                v.push(report_max_frac.to_string());
                if let Some(sig) = self.min_sig {
                    v.push("minimumSignificantDigits".to_owned());
                    v.push(sig.to_string());
                }
                if let Some(sig) = self.max_sig {
                    v.push("maximumSignificantDigits".to_owned());
                    v.push(sig.to_string());
                }
                v
            }
        }

        // --- collator --------------------------------------------------------
        pub(crate) struct Collator {
            col: *mut c_void,
            locale: String,
            usage: String,
            sensitivity: String,
            ignore_punctuation: bool,
            numeric: bool,
            case_first: String,
            /// Root-order comparison of printable ASCII text (built on the
            /// first comparison; `None`: this collator does not qualify).
            ascii: std::cell::OnceCell<Option<Box<AsciiOrder>>>,
        }

        /// The first printable ASCII character, and how many there are.
        const ASCII_FIRST: u8 = 0x20;
        const ASCII_COUNT: usize = 95;

        /// V8's fast path for `localeCompare` (`Intl::CompareStrings`): for
        /// text made only of printable ASCII, an English/root collator
        /// with default options orders exactly by the characters' primary
        /// weights, then (all equal) by their secondary and tertiary
        /// weights, one weight per character (no contractions,
        /// expansions or ignorables among them). The ranks are taken from
        /// ICU itself and checked against it, so the result is the
        /// collator's; anything else goes to `ucol_strcollUTF8`. Sorting
        /// with `localeCompare` (CNN's charts: millions of comparisons)
        /// otherwise spends most of its time crossing into ICU.
        pub(crate) struct AsciiOrder {
            /// Rank per level and character (`c - ASCII_FIRST`); secondary
            /// and tertiary ranks only order characters of equal primary
            /// (resp. secondary) rank, which is all those levels compare.
            levels: [[u8; ASCII_COUNT]; 3],
        }

        impl AsciiOrder {
            /// The order of `locale`'s collator with default options, if it
            /// is English or root (no extension keywords) and agrees with
            /// ICU.
            pub(crate) fn for_locale(locale: &str) -> Option<AsciiOrder> {
                let lang = locale.split(['-', '_']).next().unwrap_or("");
                if !matches!(lang, "en" | "und" | "root" | "") || locale.contains("-u-") {
                    return None;
                }
                Self::build(locale)
            }

            fn build(locale: &str) -> Option<AsciiOrder> {
                let cloc = cs(locale).ok()?;
                let open = |strength: i32| -> Option<*mut c_void> {
                    let mut e = U_ZERO_ERROR;
                    let col = unsafe { ucol_open(cloc.as_ptr(), &mut e) };
                    if col.is_null() || e > 0 {
                        if !col.is_null() {
                            unsafe { ucol_close(col) };
                        }
                        return None;
                    }
                    unsafe { ucol_setAttribute(col, 5, strength, &mut e) };
                    if e > 0 {
                        unsafe { ucol_close(col) };
                        return None;
                    }
                    Some(col)
                };
                let cols: Vec<*mut c_void> = [0, 1, 2].into_iter().filter_map(open).collect();
                let built = (cols.len() == 3).then(|| Self::rank(&cols)).flatten();
                for col in cols {
                    unsafe { ucol_close(col) };
                }
                built
            }

            fn strcoll(col: *mut c_void, a: &[u8], b: &[u8]) -> Option<i32> {
                let mut e = U_ZERO_ERROR;
                let r = unsafe {
                    ucol_strcollUTF8(
                        col,
                        a.as_ptr() as *const c_char,
                        a.len() as i32,
                        b.as_ptr() as *const c_char,
                        b.len() as i32,
                        &mut e,
                    )
                };
                (e <= 0).then_some(r.signum())
            }

            /// `cols`: primary, secondary and tertiary strength collators.
            fn rank(cols: &[*mut c_void]) -> Option<AsciiOrder> {
                let mut chars: Vec<u8> = (ASCII_FIRST..ASCII_FIRST + ASCII_COUNT as u8).collect();
                let mut failed = false;
                chars.sort_by(|a, b| match Self::strcoll(cols[2], &[*a], &[*b]) {
                    Some(r) => r.cmp(&0),
                    None => {
                        failed = true;
                        std::cmp::Ordering::Equal
                    }
                });
                if failed {
                    return None;
                }
                let mut levels = [[0u8; ASCII_COUNT]; 3];
                let mut rank = [0u8; 3];
                for i in 1..chars.len() {
                    let (prev, c) = (chars[i - 1], chars[i]);
                    // The first level at which `c` differs from the
                    // character before it in the full order.
                    let mut differs = 3;
                    for (level, col) in cols.iter().enumerate() {
                        match Self::strcoll(*col, &[prev], &[c])? {
                            0 => {}
                            r if r < 0 => {
                                differs = level;
                                break;
                            }
                            _ => return None,
                        }
                    }
                    if differs == 3 {
                        // Equal at every level: no weight of its own (an
                        // ignorable), which this order cannot express.
                        return None;
                    }
                    rank[differs] += 1;
                    for r in &mut rank[differs + 1..] {
                        *r = 0;
                    }
                    for level in 0..3 {
                        levels[level][usize::from(c - ASCII_FIRST)] = rank[level];
                    }
                }
                let order = AsciiOrder { levels };
                order.agrees_with(cols[2]).then_some(order)
            }

            /// Pseudo-random strings (biased towards case and punctuation
            /// variants of each other) order as ICU orders them.
            fn agrees_with(&self, col: *mut c_void) -> bool {
                const ALPHABET: &[u8] = b"aAbBzZ09 -_.,'\"!?/()[]{}@#$%&*+=<>|~`^\\:;eE";
                let mut seed = 0x9e37_79b9_7f4a_7c15u64;
                let mut next = move || {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed
                };
                let string = |next: &mut dyn FnMut() -> u64| -> Vec<u8> {
                    let len = (next() % 6) as usize;
                    (0..len)
                        .map(|_| {
                            let r = next();
                            if r.is_multiple_of(3) {
                                ASCII_FIRST + (r >> 8) as u8 % ASCII_COUNT as u8
                            } else {
                                ALPHABET[(r >> 8) as usize % ALPHABET.len()]
                            }
                        })
                        .collect()
                };
                (0..3000).all(|_| {
                    let a = string(&mut next);
                    let mut b = string(&mut next);
                    if next() % 2 == 0 {
                        // Often a shared prefix: later levels decide.
                        b = [a.as_slice(), b.as_slice()].concat();
                        if let Some(x) = b.first_mut() {
                            x.make_ascii_uppercase();
                        }
                    }
                    self.compare(&a, &b)
                        .is_some_and(|r| Self::strcoll(col, &a, &b) == Some(r))
                })
            }

            #[cfg(test)]
            pub(crate) fn check_against_icu(locale: &str) {
                let order = Self::for_locale(locale).expect("English order");
                let cloc = cs(locale).unwrap();
                let mut e = U_ZERO_ERROR;
                let col = unsafe { ucol_open(cloc.as_ptr(), &mut e) };
                assert!(!col.is_null() && e <= 0);
                let chars: Vec<u8> = (ASCII_FIRST..0x7f).collect();
                let mut strings: Vec<Vec<u8>> = vec![Vec::new()];
                strings.extend(chars.iter().map(|&c| vec![c]));
                for &a in &chars {
                    for &b in b"aA0 -_.Zz" {
                        strings.push(vec![a, b]);
                        strings.push(vec![b, a]);
                    }
                }
                let words = "apple Apple APPLE app-le 2024-01 2024-01-02 co-op coop a_b a.b";
                for w in words.split(' ') {
                    strings.push(w.as_bytes().to_vec());
                }
                strings.push(b"app le".to_vec());
                for a in &strings {
                    for b in &strings {
                        assert_eq!(
                            order.compare(a, b),
                            Self::strcoll(col, a, b),
                            "{:?} vs {:?}",
                            String::from_utf8_lossy(a),
                            String::from_utf8_lossy(b)
                        );
                    }
                }
                assert_eq!(order.compare("é".as_bytes(), b"e"), None);
                assert_eq!(order.compare(b"a\tb", b"a"), None);
                unsafe { ucol_close(col) };
                assert!(Self::for_locale("da").is_none());
                assert!(Self::for_locale("en-US-u-kn").is_none());
            }

            /// `None` unless both are printable ASCII.
            pub(crate) fn compare(&self, a: &[u8], b: &[u8]) -> Option<i32> {
                let printable = |s: &[u8]| s.iter().all(|c| (ASCII_FIRST..0x7f).contains(c));
                if !printable(a) || !printable(b) {
                    return None;
                }
                for level in &self.levels {
                    for (x, y) in a.iter().zip(b) {
                        let (x, y) = (
                            level[usize::from(x - ASCII_FIRST)],
                            level[usize::from(y - ASCII_FIRST)],
                        );
                        if x != y {
                            return Some(if x < y { -1 } else { 1 });
                        }
                    }
                    if a.len() != b.len() {
                        // No ignorables: the shorter one is a prefix.
                        return Some(if a.len() < b.len() { -1 } else { 1 });
                    }
                }
                Some(0)
            }
        }

        impl Drop for Collator {
            fn drop(&mut self) {
                unsafe { ucol_close(self.col) };
            }
        }

        impl Collator {
            pub(crate) fn open(locale: &str, opts: &str) -> Result<Collator, String> {
                let cloc = cs(locale)?;
                let mut e = U_ZERO_ERROR;
                let col = unsafe { ucol_open(cloc.as_ptr(), &mut e) };
                if col.is_null() || e > 0 {
                    return Err(format!("cannot open collator: {}", err_name(e)));
                }
                let sensitivity = super::opt(opts, "sensitivity")
                    .unwrap_or("variant")
                    .to_owned();
                let numeric = super::opt(opts, "numeric") == Some("1");
                let ignore_punctuation = super::opt(opts, "ignorePunct") == Some("1");
                let case_first = super::opt(opts, "caseFirst").unwrap_or("false").to_owned();
                let usage = super::opt(opts, "usage").unwrap_or("sort").to_owned();
                unsafe {
                    let strength = match sensitivity.as_str() {
                        "base" | "case" => 0,
                        "accent" => 1,
                        _ => 2,
                    };
                    ucol_setAttribute(col, 5, strength, &mut e);
                    if sensitivity == "case" {
                        ucol_setAttribute(col, 3, 17, &mut e);
                    }
                    if numeric {
                        ucol_setAttribute(col, 7, 17, &mut e);
                    }
                    if ignore_punctuation {
                        ucol_setAttribute(col, 1, 20, &mut e);
                    }
                    match case_first.as_str() {
                        "upper" => ucol_setAttribute(col, 2, 25, &mut e),
                        "lower" => ucol_setAttribute(col, 2, 24, &mut e),
                        _ => {}
                    }
                }
                if e > 0 {
                    unsafe { ucol_close(col) };
                    return Err(format!("cannot configure collator: {}", err_name(e)));
                }
                Ok(Collator {
                    col,
                    locale: locale.to_owned(),
                    usage,
                    sensitivity,
                    ignore_punctuation,
                    numeric,
                    case_first,
                    ascii: std::cell::OnceCell::new(),
                })
            }

            /// The ASCII order, if this collator uses English/root order
            /// with default options.
            fn ascii(&self) -> Option<&AsciiOrder> {
                self.ascii
                    .get_or_init(|| {
                        let plain = self.sensitivity == "variant"
                            && !self.numeric
                            && !self.ignore_punctuation
                            && self.case_first == "false"
                            && self.usage == "sort";
                        plain
                            .then(|| AsciiOrder::for_locale(&self.locale).map(Box::new))
                            .flatten()
                    })
                    .as_deref()
            }

            pub(super) fn compare(&self, a: &str, b: &str) -> Result<i32, String> {
                if let Some(r) = self
                    .ascii()
                    .and_then(|t| t.compare(a.as_bytes(), b.as_bytes()))
                {
                    return Ok(r);
                }
                let mut e = U_ZERO_ERROR;
                let r = unsafe {
                    ucol_strcollUTF8(
                        self.col,
                        a.as_ptr() as *const c_char,
                        a.len() as i32,
                        b.as_ptr() as *const c_char,
                        b.len() as i32,
                        &mut e,
                    )
                };
                ok(e)?;
                Ok(r.signum())
            }

            pub(super) fn resolved(&self) -> Vec<String> {
                vec![
                    "locale".to_owned(),
                    self.locale.clone(),
                    "usage".to_owned(),
                    self.usage.clone(),
                    "sensitivity".to_owned(),
                    self.sensitivity.clone(),
                    "ignorePunctuation".to_owned(),
                    i32::from(self.ignore_punctuation).to_string(),
                    "collation".to_owned(),
                    "default".to_owned(),
                    "numeric".to_owned(),
                    i32::from(self.numeric).to_string(),
                    "caseFirst".to_owned(),
                    self.case_first.clone(),
                ]
            }
        }

        // --- plural rules ----------------------------------------------------
        pub(crate) struct PluralRules {
            rules: *mut c_void,
        }

        impl Drop for PluralRules {
            fn drop(&mut self) {
                unsafe { uplrules_close(self.rules) };
            }
        }

        impl PluralRules {
            pub(crate) fn open(locale: &str, opts: &str) -> Result<PluralRules, String> {
                let cloc = cs(locale)?;
                let plural_type = super::opt(opts, "type").unwrap_or("cardinal").to_owned();
                let mut e = U_ZERO_ERROR;
                let t = if plural_type == "ordinal" { 1 } else { 0 };
                let rules = unsafe { uplrules_openForType(cloc.as_ptr(), t, &mut e) };
                if rules.is_null() || e > 0 {
                    return Err(format!("cannot open plural rules: {}", err_name(e)));
                }
                Ok(PluralRules { rules })
            }

            pub(super) fn select(&self, n: f64) -> Result<String, String> {
                with_buf(|ptr, len, e| unsafe { uplrules_select(self.rules, n, ptr, len, e) })
            }

            pub(super) fn categories(&self) -> Result<Vec<String>, String> {
                let mut e = U_ZERO_ERROR;
                let en = unsafe { uplrules_getKeywords(self.rules, &mut e) };
                if en.is_null() || e > 0 {
                    return Err(err_name(e));
                }
                let mut out = Vec::new();
                loop {
                    let mut len = 0i32;
                    let p = unsafe { uenum_next(en, &mut len, &mut e) };
                    if p.is_null() || e > 0 {
                        break;
                    }
                    out.push(c_string(p));
                }
                unsafe { uenum_close(en) };
                Ok(out)
            }
        }

        // --- relative time ---------------------------------------------------
        pub(crate) struct RelativeFmt {
            fmt: *mut c_void,
            locale: String,
            numeric: String,
        }

        impl Drop for RelativeFmt {
            fn drop(&mut self) {
                unsafe { ureldatefmt_close(self.fmt) };
            }
        }

        fn relative_unit(unit: &str) -> Option<i32> {
            Some(match unit {
                "year" => 0,
                "quarter" => 1,
                "month" => 2,
                "week" => 3,
                "day" => 4,
                "hour" => 5,
                "minute" => 6,
                "second" => 7,
                _ => return None,
            })
        }

        impl RelativeFmt {
            pub(crate) fn open(locale: &str, opts: &str) -> Result<RelativeFmt, String> {
                let cloc = cs(locale)?;
                let style = super::opt(opts, "style").unwrap_or("long").to_owned();
                let numeric = super::opt(opts, "numeric").unwrap_or("always").to_owned();
                let width = match style.as_str() {
                    "short" => 1,
                    "narrow" => 2,
                    _ => 0,
                };
                let mut e = U_ZERO_ERROR;
                let fmt = unsafe {
                    ureldatefmt_open(cloc.as_ptr(), std::ptr::null_mut(), width, 0x100, &mut e)
                };
                if fmt.is_null() || e > 0 {
                    return Err(format!("cannot open relative formatter: {}", err_name(e)));
                }
                Ok(RelativeFmt {
                    fmt,
                    locale: locale.to_owned(),
                    numeric,
                })
            }

            pub(super) fn format(&self, n: f64, unit: &str) -> Result<String, String> {
                let u = relative_unit(unit)
                    .ok_or_else(|| format!("invalid relative time unit: {unit}"))?;
                if self.numeric == "auto" {
                    with_buf(|ptr, len, e| unsafe {
                        ureldatefmt_format(self.fmt, n, u, ptr, len, e)
                    })
                } else {
                    with_buf(|ptr, len, e| unsafe {
                        ureldatefmt_formatNumeric(self.fmt, n, u, ptr, len, e)
                    })
                }
            }

            pub(super) fn parts(&self, n: f64, unit: &str) -> Result<Vec<String>, String> {
                let text = self.format(n, unit)?;
                let number = format_number(n.abs(), &self.locale);
                if let Some(i) = text.find(&number) {
                    let end = i + number.len();
                    Ok(vec![
                        "literal".to_owned(),
                        text[..i].to_owned(),
                        "integer".to_owned(),
                        number,
                        "literal".to_owned(),
                        text[end..].to_owned(),
                    ])
                } else {
                    Ok(vec!["literal".to_owned(), text])
                }
            }
        }

        fn format_number(n: f64, locale: &str) -> String {
            let Ok(cloc) = cs(locale) else {
                return n.to_string();
            };
            let mut e = U_ZERO_ERROR;
            let f = unsafe {
                unum_open(
                    1,
                    std::ptr::null(),
                    0,
                    cloc.as_ptr(),
                    std::ptr::null_mut(),
                    &mut e,
                )
            };
            if f.is_null() || e > 0 {
                return n.to_string();
            }
            let s = with_buf(|ptr, len, e| unsafe {
                unum_formatDouble(f, n, ptr, len, std::ptr::null_mut(), e)
            })
            .unwrap_or_else(|_| n.to_string());
            unsafe { unum_close(f) };
            s
        }

        // --- list formatter --------------------------------------------------
        pub(crate) struct ListFmt {
            fmt: *mut c_void,
        }

        impl Drop for ListFmt {
            fn drop(&mut self) {
                unsafe { ulistfmt_close(self.fmt) };
            }
        }

        impl ListFmt {
            pub(crate) fn open(locale: &str, opts: &str) -> Result<ListFmt, String> {
                let cloc = cs(locale)?;
                let list_type = super::opt(opts, "type").unwrap_or("conjunction").to_owned();
                let style = super::opt(opts, "style").unwrap_or("long").to_owned();
                let t = match list_type.as_str() {
                    "disjunction" => 1,
                    "unit" => 2,
                    _ => 0,
                };
                let w = match style.as_str() {
                    "short" => 1,
                    "narrow" => 2,
                    _ => 0,
                };
                let mut e = U_ZERO_ERROR;
                let fmt = unsafe { ulistfmt_openForType(cloc.as_ptr(), t, w, &mut e) };
                if fmt.is_null() || e > 0 {
                    return Err(format!("cannot open list formatter: {}", err_name(e)));
                }
                Ok(ListFmt { fmt })
            }

            pub(super) fn format(&self, items: &[String]) -> Result<String, String> {
                let u: Vec<Vec<UChar>> = items.iter().map(|s| utf16(s)).collect();
                let ptrs: Vec<*const UChar> = u.iter().map(|s| s.as_ptr()).collect();
                let lens: Vec<i32> = u.iter().map(|s| s.len() as i32).collect();
                with_buf(|ptr, len, e| unsafe {
                    ulistfmt_format(
                        self.fmt,
                        ptrs.as_ptr(),
                        lens.as_ptr(),
                        items.len() as i32,
                        ptr,
                        len,
                        e,
                    )
                })
            }

            pub(super) fn parts(&self, items: &[String]) -> Result<Vec<String>, String> {
                let text = self.format(items)?;
                let mut out = Vec::with_capacity(items.len() * 2);
                let mut pos = 0usize;
                for item in items {
                    if let Some(i) = text[pos..].find(item.as_str()) {
                        let start = pos + i;
                        if start > pos {
                            out.push("literal".to_owned());
                            out.push(text[pos..start].to_owned());
                        }
                        out.push("element".to_owned());
                        out.push(item.clone());
                        pos = start + item.len();
                    }
                }
                if pos < text.len() {
                    out.push("literal".to_owned());
                    out.push(text[pos..].to_owned());
                }
                Ok(out)
            }
        }

        // --- display names ---------------------------------------------------
        pub(crate) struct DisplayNames {
            fmt: *mut c_void,
            locale: String,
            name_type: String,
        }

        impl Drop for DisplayNames {
            fn drop(&mut self) {
                unsafe { uldn_close(self.fmt) };
            }
        }

        impl DisplayNames {
            pub(crate) fn open(locale: &str, opts: &str) -> Result<DisplayNames, String> {
                let cloc = cs(locale)?;
                let name_type = super::opt(opts, "type").unwrap_or("language").to_owned();
                let mut ctxs = [0x100i32]; // UDISPCTX_CAPITALIZATION_NONE
                let mut e = U_ZERO_ERROR;
                let fmt =
                    unsafe { uldn_openForContext(cloc.as_ptr(), ctxs.as_mut_ptr(), 1, &mut e) };
                if fmt.is_null() || e > 0 {
                    return Err(format!("cannot open display names: {}", err_name(e)));
                }
                Ok(DisplayNames {
                    fmt,
                    locale: locale.to_owned(),
                    name_type,
                })
            }

            pub(super) fn of(&self, code: &str) -> Result<Option<String>, String> {
                if let Some(name) = super::chrome_name(&self.locale, &self.name_type, code) {
                    return Ok(Some(name.to_owned()));
                }
                let c = cs(code)?;
                let mut e = U_ZERO_ERROR;
                let mut buf = Buf::new();
                let n = match self.name_type.as_str() {
                    "language" => unsafe {
                        uldn_languageDisplayName(
                            self.fmt,
                            c.as_ptr(),
                            buf.data.as_mut_ptr(),
                            buf.data.len() as i32,
                            &mut e,
                        )
                    },
                    "region" => unsafe {
                        uldn_regionDisplayName(
                            self.fmt,
                            c.as_ptr(),
                            buf.data.as_mut_ptr(),
                            buf.data.len() as i32,
                            &mut e,
                        )
                    },
                    "script" => unsafe {
                        uldn_scriptDisplayName(
                            self.fmt,
                            c.as_ptr(),
                            buf.data.as_mut_ptr(),
                            buf.data.len() as i32,
                            &mut e,
                        )
                    },
                    "currency" => {
                        // (Terminated; ICU gives a code it does not know back:
                        // that is this buffer.)
                        let mut cur = utf16(code);
                        cur.push(0);
                        let mut choice: UBool = 0;
                        let mut len = 0i32;
                        let p = unsafe {
                            ucurr_getName(
                                cur.as_ptr(),
                                cs(&self.locale)?.as_ptr(),
                                1, // UCURR_LONG_NAME
                                &mut choice,
                                &mut len,
                                &mut e,
                            )
                        };
                        if p.is_null() || p == cur.as_ptr() || e > 0 || len <= 0 {
                            return Ok(None);
                        }
                        return Ok(Some(String::from_utf16_lossy(unsafe {
                            std::slice::from_raw_parts(p, len as usize)
                        })));
                    }
                    _ => return Ok(None),
                };
                if e > 0 || n <= 0 {
                    return Ok(None);
                }
                Ok(Some(buf.string(n)))
            }
        }

        // --- break iterator --------------------------------------------------
        pub(crate) struct BreakIter {
            bi: *mut c_void,
            granularity: String,
        }

        impl Drop for BreakIter {
            fn drop(&mut self) {
                unsafe { ubrk_close(self.bi) };
            }
        }

        impl BreakIter {
            pub(crate) fn open(locale: &str, granularity: &str) -> Result<BreakIter, String> {
                let cloc = cs(locale)?;
                let kind = match granularity {
                    "word" => 1,
                    "sentence" => 3,
                    _ => 0,
                };
                let mut e = U_ZERO_ERROR;
                let bi = unsafe { ubrk_open(kind, cloc.as_ptr(), std::ptr::null(), 0, &mut e) };
                if bi.is_null() || e > 0 {
                    return Err(format!("cannot open break iterator: {}", err_name(e)));
                }
                Ok(BreakIter {
                    bi,
                    granularity: granularity.to_owned(),
                })
            }

            pub(super) fn segments(&self, input: &str) -> Result<Vec<String>, String> {
                let text = utf16(input);
                let mut e = U_ZERO_ERROR;
                unsafe { ubrk_setText(self.bi, text.as_ptr(), text.len() as i32, &mut e) };
                ok(e)?;
                let mut out = Vec::new();
                let mut prev = unsafe { ubrk_first(self.bi) };
                if prev < 0 {
                    return Ok(out);
                }
                loop {
                    let next = unsafe { ubrk_next(self.bi) };
                    if next < 0 {
                        break;
                    }
                    let status = if self.granularity == "word" {
                        unsafe { ubrk_getRuleStatus(self.bi) }
                    } else {
                        0
                    };
                    let piece = String::from_utf16_lossy(&text[prev as usize..next as usize]);
                    out.push(piece);
                    out.push(if status >= 100 { "1" } else { "0" }.to_owned());
                    prev = next;
                }
                Ok(out)
            }
        }

        // --- locales ---------------------------------------------------------
        /// The canonical name of a time zone, whose name ignores case.
        pub(crate) fn canonical_time_zone(tz: &str) -> Option<String> {
            let zone = utf16(tz);
            let mut out = vec![0u16; 128];
            let mut e = U_ZERO_ERROR;
            let n = unsafe {
                ucal_getCanonicalTimeZoneID(
                    zone.as_ptr(),
                    zone.len() as i32,
                    out.as_mut_ptr(),
                    out.len() as i32,
                    std::ptr::null_mut(),
                    &mut e,
                )
            };
            if n > 0 && e <= 0 {
                return Some(String::from_utf16_lossy(&out[..n as usize]));
            }
            let known = supported_values("timeZone", "en").ok()?;
            let name = known
                .into_iter()
                .find(|k| k.eq_ignore_ascii_case(tz) && k != tz)?;
            canonical_time_zone(&name)
        }

        pub(crate) fn default_time_zone() -> String {
            let mut e = U_ZERO_ERROR;
            let mut buf = Buf::new();
            let n = unsafe {
                ucal_getDefaultTimeZone(buf.data.as_mut_ptr(), buf.data.len() as i32, &mut e)
            };
            if e > 0 || n <= 0 {
                return "UTC".to_owned();
            }
            buf.string(n)
        }

        fn icu_locale(tag: &str) -> Result<String, String> {
            let c = cs(tag)?;
            let mut parsed_len = 0i32;
            let mut e = U_ZERO_ERROR;
            let mut out = vec![0u8; 256];
            let n = unsafe {
                uloc_forLanguageTag(
                    c.as_ptr(),
                    out.as_mut_ptr().cast(),
                    out.len() as i32,
                    &mut parsed_len,
                    &mut e,
                )
            };
            // (`und`, no language in particular, is an empty name in ICU.)
            if e > 0 || n < 0 || tag.is_empty() || parsed_len != tag.len() as i32 {
                return Err("invalid language tag".to_owned());
            }
            Ok(String::from_utf8_lossy(&out[..n as usize]).into_owned())
        }

        fn language_tag(icu_locale: &str) -> Result<String, String> {
            let c = cs(icu_locale)?;
            let mut e = U_ZERO_ERROR;
            let mut out = vec![0u8; 256];
            let n = unsafe {
                uloc_toLanguageTag(
                    c.as_ptr(),
                    out.as_mut_ptr().cast(),
                    out.len() as i32,
                    0,
                    &mut e,
                )
            };
            if e > 0 || n <= 0 {
                return Err(err_name(e));
            }
            Ok(String::from_utf8_lossy(&out[..n as usize]).into_owned())
        }

        pub(crate) fn canonicalize(tag: &str) -> Result<String, String> {
            let id = icu_locale(tag)?;
            language_tag(&id)
        }

        pub(crate) fn locale_keyword(tag: &str, keyword: &str) -> Option<String> {
            let id = icu_locale(tag).ok()?;
            let cloc = cs(&id).ok()?;
            let ckey = cs(keyword).ok()?;
            let mut out = vec![0u8; 128];
            let mut e = U_ZERO_ERROR;
            let n = unsafe {
                uloc_getKeywordValue(
                    cloc.as_ptr(),
                    ckey.as_ptr(),
                    out.as_mut_ptr().cast(),
                    out.len() as i32,
                    &mut e,
                )
            };
            if e > 0 || n <= 0 {
                return None;
            }
            Some(String::from_utf8_lossy(&out[..n as usize]).into_owned())
        }

        pub(crate) fn locale_info(tag: &str, mode: &str) -> Result<Vec<String>, String> {
            let id = icu_locale(tag)?;
            match mode {
                "canonical" => Ok(vec![language_tag(&id)?]),
                "max" => {
                    let c = cs(&id)?;
                    let mut out = vec![0u8; 256];
                    let mut e = U_ZERO_ERROR;
                    let n = unsafe {
                        uloc_addLikelySubtags(
                            c.as_ptr(),
                            out.as_mut_ptr().cast(),
                            out.len() as i32,
                            &mut e,
                        )
                    };
                    if e > 0 || n <= 0 {
                        return Err(err_name(e));
                    }
                    let max = String::from_utf8_lossy(&out[..n as usize]).into_owned();
                    Ok(vec![language_tag(&max)?])
                }
                "min" => {
                    let c = cs(&id)?;
                    let mut out = vec![0u8; 256];
                    let mut e = U_ZERO_ERROR;
                    let n = unsafe {
                        uloc_minimizeSubtags(
                            c.as_ptr(),
                            out.as_mut_ptr().cast(),
                            out.len() as i32,
                            &mut e,
                        )
                    };
                    if e > 0 || n <= 0 {
                        return Err(err_name(e));
                    }
                    let min = String::from_utf8_lossy(&out[..n as usize]).into_owned();
                    Ok(vec![language_tag(&min)?])
                }
                _ => {
                    let c = cs(&id)?;
                    let mut e = U_ZERO_ERROR;
                    let lang = {
                        let mut b = [0u8; 64];
                        let n = unsafe {
                            uloc_getLanguage(c.as_ptr(), b.as_mut_ptr().cast(), 64, &mut e)
                        };
                        if e > 0 {
                            return Err(err_name(e));
                        }
                        String::from_utf8_lossy(&b[..n.max(0) as usize]).into_owned()
                    };
                    let script = {
                        let mut b = [0u8; 64];
                        let mut e2 = U_ZERO_ERROR;
                        let n = unsafe {
                            uloc_getScript(c.as_ptr(), b.as_mut_ptr().cast(), 64, &mut e2)
                        };
                        if e2 > 0 || n <= 0 {
                            String::new()
                        } else {
                            String::from_utf8_lossy(&b[..n as usize]).into_owned()
                        }
                    };
                    let region = {
                        let mut b = [0u8; 64];
                        let mut e2 = U_ZERO_ERROR;
                        let n = unsafe {
                            uloc_getCountry(c.as_ptr(), b.as_mut_ptr().cast(), 64, &mut e2)
                        };
                        if e2 > 0 || n <= 0 {
                            String::new()
                        } else {
                            String::from_utf8_lossy(&b[..n as usize]).into_owned()
                        }
                    };
                    let direction = if unsafe { uloc_isRightToLeft(c.as_ptr()) } != 0 {
                        "rtl"
                    } else {
                        "ltr"
                    };
                    let calendar = match locale_keyword(&id, "calendar").as_deref() {
                        Some("gregorian") => "gregory".to_owned(),
                        Some(v) => v.to_owned(),
                        None => String::new(),
                    };
                    let numbers = locale_keyword(&id, "numbers").unwrap_or_default();
                    let hour_cycle = locale_keyword(&id, "hours").unwrap_or_default();
                    // Week data from a calendar for this locale.
                    let mut first_day = 1;
                    let mut minimal_days = 1;
                    let mut weekend = vec![6, 7];
                    let mut e2 = U_ZERO_ERROR;
                    let cal = unsafe { ucal_open(std::ptr::null(), -1, c.as_ptr(), 0, &mut e2) };
                    if !cal.is_null() && e2 <= 0 {
                        first_day = unsafe { ucal_getAttribute(cal, 0) };
                        minimal_days = unsafe { ucal_getAttribute(cal, 1) };
                        weekend.clear();
                        // 2024-01-01 was a Monday; walk one week.
                        let monday = 1_704_067_200_000.0;
                        for d in 0..7 {
                            let ms = monday + f64::from(d) * 86_400_000.0;
                            let mut e3 = U_ZERO_ERROR;
                            unsafe { ucal_setMillis(cal, ms, &mut e3) };
                            let w = unsafe { ucal_isWeekend(cal, ms, &mut e3) };
                            if w != 0 {
                                weekend.push(d + 1);
                            }
                        }
                        unsafe { ucal_close(cal) };
                    }
                    Ok(vec![
                        "language".to_owned(),
                        lang,
                        "script".to_owned(),
                        script,
                        "region".to_owned(),
                        region,
                        "calendar".to_owned(),
                        calendar,
                        "numberingSystem".to_owned(),
                        numbers,
                        "hourCycle".to_owned(),
                        hour_cycle,
                        "direction".to_owned(),
                        direction.to_owned(),
                        "firstDay".to_owned(),
                        first_day.to_string(),
                        "minimalDays".to_owned(),
                        minimal_days.to_string(),
                        "weekend".to_owned(),
                        weekend
                            .iter()
                            .map(|d| d.to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                    ])
                }
            }
        }

        fn enum_strings(en: *mut c_void) -> Vec<String> {
            let mut out = Vec::new();
            let mut e = U_ZERO_ERROR;
            loop {
                let mut len = 0i32;
                let p = unsafe { uenum_next(en, &mut len, &mut e) };
                if p.is_null() || e > 0 {
                    break;
                }
                out.push(c_string(p));
            }
            unsafe { uenum_close(en) };
            out
        }

        pub(crate) fn supported_values(key: &str, locale: &str) -> Result<Vec<String>, String> {
            let cloc = cs(locale)?;
            let mut e = U_ZERO_ERROR;
            let en = match key {
                "calendar" => unsafe {
                    ucal_getKeywordValuesForLocale(c"calendar".as_ptr(), cloc.as_ptr(), 0, &mut e)
                },
                "collation" => unsafe {
                    ucol_getKeywordValuesForLocale(c"collation".as_ptr(), cloc.as_ptr(), 0, &mut e)
                },
                "numberingSystem" => unsafe {
                    ucal_getKeywordValuesForLocale(c"numbers".as_ptr(), cloc.as_ptr(), 0, &mut e)
                },
                "timeZone" => unsafe { ucal_openTimeZones(&mut e) },
                "currency" => unsafe { ucurr_openISOCurrencies(i32::MAX, &mut e) },
                _ => return Ok(Vec::new()),
            };
            if en.is_null() || e > 0 {
                return Err(err_name(e));
            }
            let mut v: Vec<String> = enum_strings(en);
            if key == "calendar" {
                for value in &mut v {
                    match value.as_str() {
                        "gregorian" => *value = "gregory".to_owned(),
                        "islamicc" => *value = "islamic-civil".to_owned(),
                        "ethiopic-amete-alem" => *value = "ethioaa".to_owned(),
                        _ => {}
                    }
                }
            }
            v.sort();
            v.dedup();
            Ok(v)
        }

        pub(crate) fn case_map(locale: &str, upper: bool, text: &str) -> Result<String, String> {
            let cloc = cs(locale)?;
            let src = utf16(text);
            let mut buf = Buf::new();
            loop {
                let mut e = U_ZERO_ERROR;
                let n = unsafe {
                    if upper {
                        u_strToUpper(
                            buf.data.as_mut_ptr(),
                            buf.data.len() as i32,
                            src.as_ptr(),
                            src.len() as i32,
                            cloc.as_ptr(),
                            &mut e,
                        )
                    } else {
                        u_strToLower(
                            buf.data.as_mut_ptr(),
                            buf.data.len() as i32,
                            src.as_ptr(),
                            src.len() as i32,
                            cloc.as_ptr(),
                            &mut e,
                        )
                    }
                };
                if e == U_BUFFER_OVERFLOW_ERROR || (e <= 0 && n > buf.data.len() as i32) {
                    buf.grow();
                    continue;
                }
                ok(e)?;
                return Ok(buf.string(n));
            }
        }

        // --- `Date`'s time zone (QuickJS hook) ------------------------------
        type TimeZoneHook = unsafe extern "C" fn(i64, *mut c_char, usize) -> i32;
        unsafe extern "C" {
            // The vendored QuickJS (`quickjs.c`, lumen patch).
            fn JS_SetTimeZoneHook(hook: Option<TimeZoneHook>);
        }
        const UCAL_ZONE_OFFSET: i32 = 15;
        const UCAL_DST_OFFSET: i32 = 16;
        const UCAL_STANDARD: i32 = 0;
        const UCAL_DST: i32 = 2;
        const UCAL_TZ_TRANSITION_NEXT: i32 = 0;
        const UCAL_TZ_TRANSITION_PREVIOUS_INCLUSIVE: i32 = 3;
        /// Offset intervals [`ZoneCalendar`] remembers.
        const ZONE_SPANS: usize = 8;

        /// A Gregorian calendar in the default time zone, one per thread,
        /// and the last offsets it computed: each holds from one zone
        /// transition to the next, so a run of `Date` local-time
        /// conversions (CNN's charts: over a million) asks ICU once per
        /// interval instead of once per call (~1 µs of locked calendar
        /// arithmetic each).
        struct ZoneCalendar {
            cal: *mut c_void,
            /// `[from, to)` in ms → offset in minutes.
            spans: [(UDate, UDate, i32); ZONE_SPANS],
            /// Next slot to replace.
            next: usize,
        }
        impl Drop for ZoneCalendar {
            fn drop(&mut self) {
                unsafe { ucal_close(self.cal) };
            }
        }
        thread_local! {
            static ZONE: std::cell::RefCell<Option<ZoneCalendar>> = const { std::cell::RefCell::new(None) };
        }

        pub(super) fn install_time_zone_hook() {
            // Only when ICU answers (icu.dll missing: QuickJS's own code).
            if zone_at(0, None).is_some() {
                unsafe { JS_SetTimeZoneHook(Some(time_zone_hook)) };
            }
        }

        /// QuickJS's hook: offset in minutes (`getTimezoneOffset`'s sign) at
        /// `time_ms`, the long zone name into `name` (NUL-terminated) when
        /// asked; `i32::MIN` without an answer.
        unsafe extern "C" fn time_zone_hook(
            time_ms: i64,
            name: *mut c_char,
            name_len: usize,
        ) -> i32 {
            let mut label = String::new();
            let want = !name.is_null() && name_len > 0;
            let Some(offset) = zone_at(time_ms, want.then_some(&mut label)) else {
                return i32::MIN;
            };
            if want {
                let bytes = label.as_bytes();
                let n = bytes.len().min(name_len - 1);
                // SAFETY: QuickJS passes a writable buffer of `name_len` bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), name, n);
                    *name.add(n) = 0;
                }
            }
            offset
        }

        /// The default zone's offset (minutes, `getTimezoneOffset`'s sign)
        /// at `time_ms`; its long name (standard or daylight, in the UI
        /// language) into `label` when given.
        fn zone_at(time_ms: i64, label: Option<&mut String>) -> Option<i32> {
            ZONE.with(|zone| {
                let mut zone = zone.borrow_mut();
                if zone.is_none() {
                    let mut e = U_ZERO_ERROR;
                    let cal =
                        unsafe { ucal_open(std::ptr::null(), 0, std::ptr::null(), 1, &mut e) };
                    if cal.is_null() || e > 0 {
                        return None;
                    }
                    *zone = Some(ZoneCalendar {
                        cal,
                        spans: [(0.0, 0.0, 0); ZONE_SPANS],
                        next: 0,
                    });
                }
                let zone = zone.as_mut()?;
                let t = time_ms as UDate;
                if label.is_none()
                    && let Some(&(_, _, offset)) = zone
                        .spans
                        .iter()
                        .find(|&&(from, to, _)| from <= t && t < to)
                {
                    return Some(offset);
                }
                let cal = zone.cal;
                let mut e = U_ZERO_ERROR;
                unsafe { ucal_setMillis(cal, t, &mut e) };
                let raw = unsafe { ucal_get(cal, UCAL_ZONE_OFFSET, &mut e) };
                let dst = unsafe { ucal_get(cal, UCAL_DST_OFFSET, &mut e) };
                if e > 0 {
                    return None;
                }
                let offset = -((raw + dst) / 60_000);
                // The interval around `t` without a transition (none
                // before/after: unbounded).
                let transition = |kind: i32, none: UDate| {
                    let mut at: UDate = 0.0;
                    let mut e = U_ZERO_ERROR;
                    let found =
                        unsafe { ucal_getTimeZoneTransitionDate(cal, kind, &mut at, &mut e) };
                    match (e > 0, found != 0) {
                        (true, _) => None,
                        (false, true) => Some(at),
                        (false, false) => Some(none),
                    }
                };
                if let (Some(from), Some(to)) = (
                    transition(UCAL_TZ_TRANSITION_PREVIOUS_INCLUSIVE, f64::NEG_INFINITY),
                    transition(UCAL_TZ_TRANSITION_NEXT, f64::INFINITY),
                ) && from <= t
                    && t < to
                {
                    zone.spans[zone.next] = (from, to, offset);
                    zone.next = (zone.next + 1) % ZONE_SPANS;
                }
                if let Some(label) = label {
                    let locale = std::ffi::CString::new(system_locale().replace('-', "_")).ok()?;
                    let kind = if dst != 0 { UCAL_DST } else { UCAL_STANDARD };
                    let mut buf = [0u16; 96];
                    let mut e = U_ZERO_ERROR;
                    let n = unsafe {
                        ucal_getTimeZoneDisplayName(
                            cal,
                            kind,
                            locale.as_ptr(),
                            buf.as_mut_ptr(),
                            buf.len() as i32,
                            &mut e,
                        )
                    };
                    if e <= 0 && n > 0 {
                        *label = String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]);
                    }
                }
                Some(offset)
            })
        }

        pub(super) fn system_locale() -> String {
            use windows_sys::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
            let langid = unsafe { GetUserDefaultUILanguage() };
            let mut buf = [0u16; 85];
            let n =
                unsafe { LCIDToLocaleName(langid as u32, buf.as_mut_ptr(), buf.len() as i32, 0) };
            if n > 1 {
                String::from_utf16_lossy(&buf[..(n - 1) as usize])
            } else {
                "en-US".to_owned()
            }
        }
    }
}
