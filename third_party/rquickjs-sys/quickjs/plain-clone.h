/* Lumen patch: structured clones of plain data without running JavaScript.

   "Plain" is what almost every message and database record is made of:
   objects of this realm's Object.prototype (or none) with data properties
   only, dense arrays, strings, numbers, booleans, null, undefined and
   BigInts, shared references and cycles included. For anything else these
   functions return undefined and have changed nothing: the script in
   `messaging.js` then does the whole value, errors included.

   No code of the page runs in here, so the objects walked cannot change. */

typedef struct {
    JSObject *from;
    uint32_t index;
    JSObject *to; /* borrowed: the root copy owns it */
} PlainSeen;

typedef struct {
    JSContext *ctx;
    StringBuffer *b; /* JS_PlainWire() only */
    PlainSeen *table; /* open addressing, 'size' is 0 or a power of two */
    uint32_t size, count;
} PlainWalk;

enum { PLAIN_ERROR = -1, PLAIN_NOT = 0, PLAIN_OK = 1 };

static PlainSeen *plain_slot(PlainSeen *table, uint32_t size, JSObject *p)
{
    uint32_t h = (uint32_t)(((uintptr_t)p >> 4) * 0x9E3779B1u);
    h ^= h >> 15;
    /* (never full: plain_seen() keeps a quarter free) */
    while (table[h & (size - 1)].from && table[h & (size - 1)].from != p)
        h++;
    return &table[h & (size - 1)];
}

/* The entry of 'p'; '*known' tells whether it was there already. Valid until
   the next call. NULL: out of memory. */
static PlainSeen *plain_seen(PlainWalk *w, JSObject *p, bool *known)
{
    PlainSeen *e;
    if (w->count >= w->size / 4 * 3) {
        uint32_t i, size = w->size ? w->size * 2 : 64;
        PlainSeen *table = js_mallocz(w->ctx, sizeof(*table) * size);
        if (!table)
            return NULL;
        for (i = 0; i < w->size; i++) {
            if (w->table[i].from)
                *plain_slot(table, size, w->table[i].from) = w->table[i];
        }
        js_free(w->ctx, w->table);
        w->table = table;
        w->size = size;
    }
    e = plain_slot(w->table, w->size, p);
    *known = e->from != NULL;
    if (!*known) {
        e->from = p;
        e->index = w->count++;
        e->to = NULL;
    }
    return e;
}

/* a dense array without other properties */
static bool plain_is_array(JSObject *p)
{
    JSValueConst len;
    if (p->class_id != JS_CLASS_ARRAY || !p->fast_array || p->shape->prop_count != 1)
        return false;
    len = p->prop[0].u.value;
    return JS_VALUE_GET_TAG(len) == JS_TAG_INT &&
        (uint32_t)JS_VALUE_GET_INT(len) == p->u.array.count;
}

/* Whether 'p' is a plain object. '*sorted' tells whether its properties are to
   be taken in another order than the shape's (names that are array indexes come
   first), '*whole' whether all of them are copied as they are. */
static bool plain_is_object(JSContext *ctx, JSObject *p, bool *sorted, bool *whole)
{
    JSShape *sh = p->shape;
    JSShapeProperty *prs = get_shape_prop(sh);
    uint32_t index;
    int i;

    if (p->class_id != JS_CLASS_OBJECT || p->is_exotic || p->has_late_own ||
        (sh->proto && sh->proto != JS_VALUE_GET_OBJ(ctx->class_proto[JS_CLASS_OBJECT])))
        return false;
    *sorted = false;
    *whole = sh->is_hashed && sh->proto && !sh->deleted_prop_count;
    for (i = 0; i < sh->prop_count; i++, prs++) {
        if (prs->atom == JS_ATOM_NULL)
            continue;
        if (prs->flags != JS_PROP_C_W_E)
            *whole = false;
        if (!(prs->flags & JS_PROP_ENUMERABLE))
            continue;
        if (JS_AtomGetKind(ctx, prs->atom) != JS_ATOM_KIND_STRING) {
            *whole = false;
            continue;
        }
        if (prs->flags & JS_PROP_TMASK)
            return false;
        if (JS_AtomIsArrayIndex(ctx, &index, prs->atom))
            *sorted = true;
    }
    return true;
}

static bool plain_is_listed(JSContext *ctx, JSShapeProperty *prs)
{
    return prs->atom != JS_ATOM_NULL && (prs->flags & JS_PROP_ENUMERABLE) &&
        JS_AtomGetKind(ctx, prs->atom) == JS_ATOM_KIND_STRING;
}

static int plain_put_quoted(StringBuffer *b, JSValueConst v)
{
    JSString *p;
    uint32_t i, len;
    JSValue q;

    if (JS_VALUE_GET_TAG(v) == JS_TAG_STRING) {
        p = JS_VALUE_GET_STRING(v);
        len = p->len;
        if (p->is_wide_char) {
            const uint16_t *s = str16(p);
            for (i = 0; i < len; i++) {
                if (s[i] < 32 || s[i] == '"' || s[i] == '\\' || is_surrogate(s[i]))
                    goto slow;
            }
        } else {
            const uint8_t *s = str8(p);
            for (i = 0; i < len; i++) {
                if (s[i] < 32 || s[i] == '"' || s[i] == '\\')
                    goto slow;
            }
        }
        string_buffer_putc8(b, '"');
        string_buffer_concat(b, p, 0, len);
        return string_buffer_putc8(b, '"');
    }
 slow:
    q = JS_ToQuotedString(b->ctx, v);
    if (JS_IsException(q))
        return string_buffer_set_error(b);
    return string_buffer_concat_value_free(b, q);
}

static int plain_wire(PlainWalk *w, JSValueConst v);
/* Writes `,["name",` at once; false when the name or the buffer needs care. */
static bool plain_put_name(StringBuffer *b, JSString *name, bool first)
{
    const uint8_t *s = str8(name);
    uint8_t *out;
    uint32_t i, len = name->len;

    if (name->is_wide_char || b->is_wide_char || b->error_status ||
        (b->size - b->len < (int64_t)len + 5 && string_buffer_realloc(b, b->len + len + 5, 0)))
        return false;
    out = &str8(b->str)[b->len];
    if (!first)
        *out++ = ',';
    *out++ = '[';
    *out++ = '"';
    for (i = 0; i < len; i++) {
        if (s[i] < 32 || s[i] == '"' || s[i] == '\\')
            return false;
        out[i] = s[i];
    }
    out += len;
    *out++ = '"';
    *out++ = ',';
    b->len = out - str8(b->str);
    return true;
}


static int plain_wire_property(PlainWalk *w, JSAtom atom, JSValueConst v, bool first)
{
    StringBuffer *b = w->b;
    int ret;

    if (!__JS_AtomIsTaggedInt(atom) && plain_put_name(b, w->ctx->rt->atom_array[atom], first)) {
        ret = plain_wire(w, v);
        string_buffer_putc8(b, ']');
        return ret;
    }
    string_buffer_puts8(b, first ? "[" : ",[");
    if (__JS_AtomIsTaggedInt(atom)) {
        char buf[16];
        string_buffer_putc8(b, '"');
        string_buffer_write8(b, (uint8_t *)buf, u32toa(buf, __JS_AtomToUInt32(atom)));
        string_buffer_putc8(b, '"');
    } else {
        plain_put_quoted(b, JS_MKPTR(JS_TAG_STRING, w->ctx->rt->atom_array[atom]));
    }
    string_buffer_putc8(b, ',');
    ret = plain_wire(w, v);
    string_buffer_putc8(b, ']');
    return ret;
}

/* Writes 'v' as `clone()` of `messaging.js` does. */
static int plain_wire(PlainWalk *w, JSValueConst v)
{
    JSContext *ctx = w->ctx;
    StringBuffer *b = w->b;
    JSObject *p;
    PlainSeen *seen;
    bool known, sorted, whole;
    char buf[32];
    uint32_t i;
    int ret;
    double d;

    switch (JS_VALUE_GET_NORM_TAG(v)) {
    case JS_TAG_STRING:
    case JS_TAG_STRING_ROPE:
        return plain_put_quoted(b, v) ? PLAIN_ERROR : PLAIN_OK;
    case JS_TAG_INT:
        return string_buffer_write8(b, (uint8_t *)buf, i32toa(buf, JS_VALUE_GET_INT(v))) ? PLAIN_ERROR : PLAIN_OK;
    case JS_TAG_FLOAT64:
        d = JS_VALUE_GET_FLOAT64(v);
        if (isnan(d))
            ret = string_buffer_puts8(b, "[\"nan\"]");
        else if (isinf(d))
            ret = string_buffer_puts8(b, d > 0 ? "[\"inf\",1]" : "[\"inf\",-1]");
        else if (d == 0 && signbit(d))
            ret = string_buffer_puts8(b, "[\"-0\"]");
        else
            ret = string_buffer_concat_value(b, v);
        return ret ? PLAIN_ERROR : PLAIN_OK;
    case JS_TAG_BOOL:
    case JS_TAG_NULL:
        return string_buffer_concat_value(b, v) ? PLAIN_ERROR : PLAIN_OK;
    case JS_TAG_UNDEFINED:
        return string_buffer_puts8(b, "[\"u\"]") ? PLAIN_ERROR : PLAIN_OK;
    case JS_TAG_SHORT_BIG_INT:
    case JS_TAG_BIG_INT:
        string_buffer_puts8(b, "[\"big\",\"");
        string_buffer_concat_value(b, v);
        return string_buffer_puts8(b, "\"]") ? PLAIN_ERROR : PLAIN_OK;
    case JS_TAG_OBJECT:
        break;
    default:
        return PLAIN_NOT;
    }

    if (js_check_stack_overflow(ctx->rt, 0))
        return PLAIN_NOT;
    p = JS_VALUE_GET_OBJ(v);
    seen = plain_seen(w, p, &known);
    if (!seen)
        return PLAIN_ERROR;
    if (known) {
        string_buffer_puts8(b, "[\"ref\",");
        string_buffer_write8(b, (uint8_t *)buf, u32toa(buf, seen->index));
        return string_buffer_putc8(b, ']') ? PLAIN_ERROR : PLAIN_OK;
    }
    if (plain_is_array(p)) {
        string_buffer_puts8(b, "[\"a\",[");
        for (i = 0; i < p->u.array.count; i++) {
            if (i)
                string_buffer_putc8(b, ',');
            ret = plain_wire(w, p->u.array.u.values[i]);
            if (ret != PLAIN_OK)
                return ret;
        }
        return string_buffer_puts8(b, "]]") ? PLAIN_ERROR : PLAIN_OK;
    }
    if (!plain_is_object(ctx, p, &sorted, &whole))
        return PLAIN_NOT;
    string_buffer_puts8(b, "[\"o\",[");
    if (sorted) {
        JSPropertyEnum *tab;
        uint32_t len;
        if (JS_GetOwnPropertyNamesInternal(ctx, &tab, &len, p, JS_GPN_STRING_MASK | JS_GPN_ENUM_ONLY))
            return PLAIN_ERROR;
        for (i = 0, ret = PLAIN_OK; i < len && ret == PLAIN_OK; i++)
            ret = plain_wire_property(w, tab[i].atom, lumen_own_data(p, tab[i].atom), i == 0);
        js_free_prop_enum(ctx, tab, len);
        if (ret != PLAIN_OK)
            return ret;
    } else {
        JSShapeProperty *prs = get_shape_prop(p->shape);
        bool first = true;
        for (i = 0; i < p->shape->prop_count; i++, prs++) {
            if (!whole && !plain_is_listed(ctx, prs))
                continue;
            ret = plain_wire_property(w, prs->atom, p->prop[i].u.value, first);
            if (ret != PLAIN_OK)
                return ret;
            first = false;
        }
    }
    return string_buffer_puts8(b, "]]") ? PLAIN_ERROR : PLAIN_OK;
}

/* The wire form of 'v' (see `messaging.js`), undefined when it is not plain. */
JS_EXTERN JSValue JS_PlainWire(JSContext *ctx, JSValueConst v);
JSValue JS_PlainWire(JSContext *ctx, JSValueConst v)
{
    StringBuffer b;
    PlainWalk w = { ctx, &b };
    int ret;

    if (string_buffer_init(ctx, &b, 64))
        return JS_EXCEPTION;
    ret = plain_wire(&w, v);
    js_free(ctx, w.table);
    if (ret == PLAIN_OK)
        return string_buffer_end(&b);
    string_buffer_free(&b);
    return ret == PLAIN_NOT ? JS_UNDEFINED : JS_EXCEPTION;
}

/* '*out' becomes the copy of 'v'; also when it was not finished, undefined if
   there is none. */
static int plain_copy(PlainWalk *w, JSValueConst v, JSValue *out)
{
    JSContext *ctx = w->ctx;
    JSObject *p, *q;
    PlainSeen *seen;
    bool known, sorted, whole;
    uint32_t i;
    int ret;

    *out = JS_UNDEFINED;
    switch (JS_VALUE_GET_NORM_TAG(v)) {
    case JS_TAG_OBJECT:
        break;
    case JS_TAG_STRING:
    case JS_TAG_STRING_ROPE:
    case JS_TAG_INT:
    case JS_TAG_FLOAT64:
    case JS_TAG_BOOL:
    case JS_TAG_NULL:
    case JS_TAG_UNDEFINED:
    case JS_TAG_SHORT_BIG_INT:
    case JS_TAG_BIG_INT:
        *out = js_dup(v);
        return PLAIN_OK;
    default:
        return PLAIN_NOT;
    }
    if (js_check_stack_overflow(ctx->rt, 0))
        return PLAIN_NOT;
    p = JS_VALUE_GET_OBJ(v);
    seen = plain_seen(w, p, &known);
    if (!seen)
        return PLAIN_ERROR;
    if (known) {
        *out = js_dup(JS_MKPTR(JS_TAG_OBJECT, seen->to));
        return PLAIN_OK;
    }
    if (plain_is_array(p)) {
        *out = js_allocate_fast_array(ctx, p->u.array.count);
        if (JS_IsException(*out))
            return PLAIN_ERROR;
        q = JS_VALUE_GET_OBJ(*out);
        seen->to = q;
        for (i = 0; i < p->u.array.count; i++) {
            ret = plain_copy(w, p->u.array.u.values[i], &q->u.array.u.values[i]);
            if (ret != PLAIN_OK)
                return ret;
        }
        return PLAIN_OK;
    }
    if (!plain_is_object(ctx, p, &sorted, &whole))
        return PLAIN_NOT;
    if (whole) {
        /* The same properties in the same order: the copy shares the shape. */
        *out = JS_NewObjectFromShape(ctx, js_dup_shape(p->shape), JS_CLASS_OBJECT, NULL);
        if (JS_IsException(*out))
            return PLAIN_ERROR;
        q = JS_VALUE_GET_OBJ(*out);
        for (i = 0; i < p->shape->prop_count; i++)
            q->prop[i].u.value = JS_UNDEFINED;
        seen->to = q;
        for (i = 0; i < p->shape->prop_count; i++) {
            ret = plain_copy(w, p->prop[i].u.value, &q->prop[i].u.value);
            if (ret != PLAIN_OK)
                return ret;
        }
        return PLAIN_OK;
    }
    *out = JS_NewObject(ctx);
    if (JS_IsException(*out))
        return PLAIN_ERROR;
    seen->to = JS_VALUE_GET_OBJ(*out);
    for (i = 0; i < p->shape->prop_count; i++) {
        /* (own indexes are listed first whenever they were added) */
        JSShapeProperty *prs = &get_shape_prop(p->shape)[i];
        JSValue x;
        if (!plain_is_listed(ctx, prs))
            continue;
        ret = plain_copy(w, p->prop[i].u.value, &x);
        if (ret != PLAIN_OK) {
            JS_FreeValue(ctx, x);
            return ret;
        }
        if (JS_DefinePropertyValue(ctx, *out, prs->atom, x, JS_PROP_C_W_E) < 0)
            return PLAIN_ERROR;
    }
    return PLAIN_OK;
}

/* A structured clone of 'v', undefined when it is not plain. */
JS_EXTERN JSValue JS_PlainClone(JSContext *ctx, JSValueConst v);
JSValue JS_PlainClone(JSContext *ctx, JSValueConst v)
{
    PlainWalk w = { ctx };
    JSValue out;
    int ret = plain_copy(&w, v, &out);

    js_free(ctx, w.table);
    if (ret == PLAIN_OK)
        return out;
    JS_FreeValue(ctx, out);
    return ret == PLAIN_NOT ? JS_UNDEFINED : JS_EXCEPTION;
}

typedef struct {
    JSContext *ctx;
    JSObject **objs; /* (a key that comes twice would free the first value) */
    int size, count;
} PlainRead;

static bool plain_tag_is(JSValueConst tag, const char *name)
{
    JSString *p = JS_VALUE_GET_STRING(tag);
    uint32_t len = strlen(name);
    return p->len == len && !p->is_wide_char && !memcmp(str8(p), name, len);
}

/* '*out' as in plain_copy() */
static int plain_read(PlainRead *r, JSValueConst wire, JSValue *out)
{
    JSContext *ctx = r->ctx;
    JSObject *p, *l, *q;
    JSValueConst *w;
    uint32_t n, i;
    int ret;

    *out = JS_UNDEFINED;
    if (!JS_IsObject(wire)) {
        *out = js_dup(wire);
        return PLAIN_OK;
    }
    if (js_check_stack_overflow(ctx->rt, 0))
        return PLAIN_NOT;
    p = JS_VALUE_GET_OBJ(wire);
    if (!plain_is_array(p) || !p->u.array.count)
        return PLAIN_NOT;
    n = p->u.array.count;
    w = vc(p->u.array.u.values);
    if (JS_VALUE_GET_TAG(w[0]) != JS_TAG_STRING)
        return PLAIN_NOT;
    if (n == 1) {
        if (plain_tag_is(w[0], "u"))
            return PLAIN_OK;
        if (plain_tag_is(w[0], "nan"))
            *out = js_float64(NAN);
        else if (plain_tag_is(w[0], "-0"))
            *out = js_float64(-0.0);
        else
            return PLAIN_NOT;
        return PLAIN_OK;
    }
    if (n != 2)
        return PLAIN_NOT;
    if (JS_VALUE_GET_TAG(w[1]) == JS_TAG_INT) {
        int k = JS_VALUE_GET_INT(w[1]);
        if (plain_tag_is(w[0], "ref") && k >= 0 && k < r->count)
            *out = js_dup(JS_MKPTR(JS_TAG_OBJECT, r->objs[k]));
        else if (plain_tag_is(w[0], "inf"))
            *out = js_float64(k > 0 ? INFINITY : -INFINITY);
        else
            return PLAIN_NOT;
        return PLAIN_OK;
    }
    if (!JS_IsObject(w[1]) || !plain_is_array(JS_VALUE_GET_OBJ(w[1])))
        return PLAIN_NOT;
    l = JS_VALUE_GET_OBJ(w[1]);
    if (r->count == r->size &&
        js_resize_array(ctx, (void **)&r->objs, sizeof(r->objs[0]), &r->size, r->count + 1))
        return PLAIN_ERROR;
    if (plain_tag_is(w[0], "a")) {
        *out = js_allocate_fast_array(ctx, l->u.array.count);
        if (JS_IsException(*out))
            return PLAIN_ERROR;
        q = JS_VALUE_GET_OBJ(*out);
        r->objs[r->count++] = JS_VALUE_GET_OBJ(js_dup(*out));
        for (i = 0; i < l->u.array.count; i++) {
            ret = plain_read(r, l->u.array.u.values[i], &q->u.array.u.values[i]);
            if (ret != PLAIN_OK)
                return ret;
        }
        return PLAIN_OK;
    }
    if (!plain_tag_is(w[0], "o"))
        return PLAIN_NOT;
    *out = JS_NewObject(ctx);
    if (JS_IsException(*out))
        return PLAIN_ERROR;
    r->objs[r->count++] = JS_VALUE_GET_OBJ(js_dup(*out));
    for (i = 0; i < l->u.array.count; i++) {
        JSValueConst pair = l->u.array.u.values[i];
        JSObject *e;
        JSAtom atom;
        JSValue x;
        if (!JS_IsObject(pair))
            return PLAIN_NOT;
        e = JS_VALUE_GET_OBJ(pair);
        if (!plain_is_array(e) || e->u.array.count != 2 ||
            JS_VALUE_GET_TAG(e->u.array.u.values[0]) != JS_TAG_STRING)
            return PLAIN_NOT;
        ret = plain_read(r, e->u.array.u.values[1], &x);
        if (ret != PLAIN_OK) {
            JS_FreeValue(ctx, x);
            return ret;
        }
        atom = JS_ValueToAtom(ctx, e->u.array.u.values[0]);
        if (atom == JS_ATOM_NULL) {
            JS_FreeValue(ctx, x);
            return PLAIN_ERROR;
        }
        ret = JS_DefinePropertyValue(ctx, *out, atom, x, JS_PROP_C_W_E);
        JS_FreeAtom(ctx, atom);
        if (ret < 0)
            return PLAIN_ERROR;
    }
    return PLAIN_OK;
}

/* The value of a parsed wire form, undefined when it is not all plain. */
JS_EXTERN JSValue JS_PlainRead(JSContext *ctx, JSValueConst wire);
JSValue JS_PlainRead(JSContext *ctx, JSValueConst wire)
{
    PlainRead r = { ctx };
    JSValue out;
    int i, ret = plain_read(&r, wire, &out);

    for (i = 0; i < r.count; i++)
        JS_FreeValue(ctx, JS_MKPTR(JS_TAG_OBJECT, r.objs[i]));
    js_free(ctx, r.objs);
    if (ret == PLAIN_OK)
        return out;
    JS_FreeValue(ctx, out);
    return ret == PLAIN_NOT ? JS_UNDEFINED : JS_EXCEPTION;
}
