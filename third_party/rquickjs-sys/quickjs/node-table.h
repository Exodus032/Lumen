/*
 * Lumen patch: the wrappers of a document's nodes by the node's number.
 * Included by quickjs.c.
 *
 * Script made this of a Map, WeakRefs and a FinalizationRegistry: 400 bytes
 * and half of the time of making a node. Here an entry is a pointer that
 * either holds its object (a node of the document) or not (the entry goes with
 * the object, and a job tells the numbers of those that went). An object knows
 * its entry by its properties for the number and the document, a proxy by
 * JSProxyData.
 */

#define NODES_OF_PAGE 64

typedef struct JSNodePage {
    uint64_t held; /* bit i: objects[i] is a counted reference */
    uint32_t count;
    JSObject *objects[NODES_OF_PAGE];
} JSNodePage;

typedef struct JSNodeTable {
    struct list_head link; /* JSRuntime.node_tables */
    JSAtom id_atom, owner_atom;
    uint32_t doc;
    uint32_t loose; /* entries that do not hold their object */
    uint32_t page_count;
    JSNodePage **pages; /* NULL where there is no entry */
    uint32_t *gone; /* for `bury`, by a job that is on its way if `told` */
    uint32_t gone_count, gone_size;
    bool told;
    JSContext *ctx;
    JSObject *object; /* the table itself, not counted */
    JSValue bury;
} JSNodeTable;

static JSValue js_node_job(JSContext *ctx, int argc, JSValueConst *argv);

static JSNodePage *node_page(JSNodeTable *t, uint32_t id)
{
    uint32_t i = id / NODES_OF_PAGE;
    return i < t->page_count ? t->pages[i] : NULL;
}

static JSObject *node_at(JSNodeTable *t, uint32_t id)
{
    JSNodePage *g = node_page(t, id);
    return g ? g->objects[id % NODES_OF_PAGE] : NULL;
}

static bool node_is_held(JSNodePage *g, uint32_t id)
{
    return g->held >> (id % NODES_OF_PAGE) & 1;
}

/* Take the entry of 'id' out; its reference is the caller's. */
static void node_clear(JSRuntime *rt, JSNodeTable *t, uint32_t id)
{
    JSNodePage *g = node_page(t, id);

    if (!node_is_held(g, id))
        t->loose--;
    g->held &= ~((uint64_t)1 << (id % NODES_OF_PAGE));
    g->objects[id % NODES_OF_PAGE] = NULL;
    if (--g->count == 0) {
        t->pages[id / NODES_OF_PAGE] = NULL;
        js_free_rt(rt, g);
    }
}

/* -1 with an exception. An entry that was there goes. */
static int node_put(JSContext *ctx, JSNodeTable *t, uint32_t id, JSObject *p, bool held)
{
    uint32_t i = id / NODES_OF_PAGE;
    JSNodePage *g;
    JSObject *old = node_at(t, id);

    if (old) {
        bool counted = node_is_held(node_page(t, id), id);
        node_clear(ctx->rt, t, id);
        if (counted)
            JS_FreeValue(ctx, JS_MKPTR(JS_TAG_OBJECT, old));
    }
    if (i >= t->page_count) {
        uint32_t n = max_uint32(i + 1, t->page_count + t->page_count / 2 + 4);
        JSNodePage **pages = js_realloc(ctx, t->pages, n * sizeof(*pages));
        if (!pages)
            return -1;
        memset(pages + t->page_count, 0, (n - t->page_count) * sizeof(*pages));
        t->pages = pages;
        t->page_count = n;
    }
    g = t->pages[i];
    if (!g) {
        g = t->pages[i] = js_mallocz(ctx, sizeof(*g));
        if (!g)
            return -1;
    }
    g->objects[id % NODES_OF_PAGE] = p;
    g->count++;
    p->is_node = 1;
    if (held) {
        g->held |= (uint64_t)1 << (id % NODES_OF_PAGE);
        js_dup(JS_MKPTR(JS_TAG_OBJECT, p));
    } else {
        t->loose++;
    }
    return 0;
}

/* free_object(): 'p' was in a table once. Its properties are still there. */
static no_inline void js_node_freed(JSRuntime *rt, JSObject *p)
{
    struct list_head *el;
    uint32_t id, doc;

    if (list_empty(&rt->node_tables))
        return;
    if (p->class_id == JS_CLASS_PROXY) {
        if (!p->u.proxy_data)
            return;
        id = p->u.proxy_data->node_id;
        doc = p->u.proxy_data->node_doc;
    } else {
        JSNodeTable *any = list_entry(rt->node_tables.next, JSNodeTable, link);
        JSProperty *pid, *pdoc;
        if (!find_own_property(&pid, p, any->id_atom) ||
            !find_own_property(&pdoc, p, any->owner_atom) ||
            JS_VALUE_GET_TAG(pid->u.value) != JS_TAG_INT ||
            JS_VALUE_GET_TAG(pdoc->u.value) != JS_TAG_INT)
            return;
        id = JS_VALUE_GET_INT(pid->u.value);
        doc = JS_VALUE_GET_INT(pdoc->u.value);
    }
    list_for_each(el, &rt->node_tables) {
        JSNodeTable *t = list_entry(el, JSNodeTable, link);
        /* (An entry that holds it: both go with a cycle, and the table's
           finalizer drops the reference.) */
        if (t->doc != doc || node_at(t, id) != p || node_is_held(node_page(t, id), id))
            continue;
        node_clear(rt, t, id);
        if (t->gone_count == t->gone_size) {
            uint32_t n = t->gone_size + t->gone_size / 2 + 16;
            uint32_t *gone = js_realloc_rt(rt, t->gone, n * sizeof(*gone));
            if (!gone)
                return; /* (its node stays until the document goes) */
            t->gone = gone;
            t->gone_size = n;
        }
        t->gone[t->gone_count++] = id;
        /* (As for a FinalizationRegistry: not when all of it goes.) */
        if (!t->told && !rt->in_free && JS_IsObject(t->bury) &&
            !t->object->free_mark && !JS_GC_MARK(t->object)) {
            JSValueConst table = JS_MKPTR(JS_TAG_OBJECT, t->object);
            t->told = js_enqueue_job(t->ctx, js_node_job, 1, &table) == 0;
        }
        return;
    }
}

static void js_node_table_finalizer(JSRuntime *rt, JSValueConst val)
{
    JSNodeTable *t = JS_GetOpaque(val, JS_CLASS_NODE_TABLE);
    uint32_t i, k;

    if (!t)
        return;
    list_del(&t->link);
    for (i = 0; i < t->page_count; i++) {
        JSNodePage *g = t->pages[i];
        if (!g)
            continue;
        for (k = 0; k < NODES_OF_PAGE; k++) {
            if (g->held >> k & 1)
                JS_FreeValueRT(rt, JS_MKPTR(JS_TAG_OBJECT, g->objects[k]));
        }
        js_free_rt(rt, g);
    }
    js_free_rt(rt, t->pages);
    js_free_rt(rt, t->gone);
    JS_FreeValueRT(rt, t->bury);
    if (t->ctx)
        JS_FreeContext(t->ctx);
    JS_FreeAtomRT(rt, t->id_atom);
    JS_FreeAtomRT(rt, t->owner_atom);
    js_free_rt(rt, t);
}

static void js_node_table_mark(JSRuntime *rt, JSValueConst val, JS_MarkFunc *mark_func)
{
    JSNodeTable *t = JS_GetOpaque(val, JS_CLASS_NODE_TABLE);
    uint32_t i, k;

    if (!t)
        return;
    JS_MarkValue(rt, t->bury, mark_func);
    if (t->ctx)
        mark_func(rt, &t->ctx->header);
    for (i = 0; i < t->page_count; i++) {
        JSNodePage *g = t->pages[i];
        uint64_t held = g ? g->held : 0;
        for (k = 0; held; k++, held >>= 1) {
            if (held & 1)
                JS_MarkValue(rt, JS_MKPTR(JS_TAG_OBJECT, g->objects[k]), mark_func);
        }
    }
}

static const JSClassShortDef js_node_table_class_def[] = {
    { JS_ATOM_Object, js_node_table_finalizer, js_node_table_mark }, /* JS_CLASS_NODE_TABLE */
};

/* The callers are the browser's own scripts: ids are numbers. */
static inline bool node_args(JSContext *ctx, JSValueConst this_val, JSValueConst id,
                             JSNodeTable **pt, uint32_t *pid)
{
    *pt = JS_GetOpaque2(ctx, this_val, JS_CLASS_NODE_TABLE);
    if (!*pt)
        return false;
    if (likely(JS_VALUE_GET_TAG(id) == JS_TAG_INT)) {
        *pid = JS_VALUE_GET_INT(id);
        return true;
    }
    return JS_ToUint32(ctx, pid, id) == 0;
}

/* get(id): the wrapper, or undefined */
static JSValue js_node_get(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    JSNodeTable *t;
    JSObject *p;
    uint32_t id;

    if (!node_args(ctx, this_val, argv[0], &t, &id))
        return JS_EXCEPTION;
    p = node_at(t, id);
    return p ? js_dup(JS_MKPTR(JS_TAG_OBJECT, p)) : JS_UNDEFINED;
}

enum {
    NODE_HELD, /* held(id): the wrapper if the entry holds it, or undefined */
    NODE_HOLD, /* hold(id): the entry holds its wrapper now; that, or undefined */
    NODE_LOOSEN, /* loosen(id): it does not any more */
    NODE_DROP, /* drop(id): there is no entry any more */
};

static JSValue js_node_change(JSContext *ctx, JSValueConst this_val, int argc,
                              JSValueConst *argv, int magic)
{
    JSNodeTable *t;
    JSObject *p;
    JSNodePage *g;
    uint32_t id;
    uint64_t bit;

    if (!node_args(ctx, this_val, argv[0], &t, &id))
        return JS_EXCEPTION;
    p = node_at(t, id);
    if (!p)
        return JS_UNDEFINED;
    g = node_page(t, id);
    bit = (uint64_t)1 << (id % NODES_OF_PAGE);
    switch (magic) {
    case NODE_HELD:
        return g->held & bit ? js_dup(JS_MKPTR(JS_TAG_OBJECT, p)) : JS_UNDEFINED;
    case NODE_HOLD:
        if (!(g->held & bit)) {
            g->held |= bit;
            t->loose--;
            js_dup(JS_MKPTR(JS_TAG_OBJECT, p));
        }
        return js_dup(JS_MKPTR(JS_TAG_OBJECT, p));
    case NODE_LOOSEN:
        if (g->held & bit) {
            g->held &= ~bit;
            t->loose++;
            /* (may be the last reference: the entry goes then) */
            JS_FreeValue(ctx, JS_MKPTR(JS_TAG_OBJECT, p));
        }
        break;
    case NODE_DROP:
        {
            bool held = (g->held & bit) != 0;
            node_clear(ctx->rt, t, id);
            if (held)
                JS_FreeValue(ctx, JS_MKPTR(JS_TAG_OBJECT, p));
        }
        break;
    }
    return JS_UNDEFINED;
}

/* put(id, wrapper, held): `wrapper` has its number and document already. */
static JSValue js_node_put(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    JSNodeTable *t;
    JSObject *p;
    uint32_t id;

    if (!node_args(ctx, this_val, argv[0], &t, &id))
        return JS_EXCEPTION;
    if (!JS_IsObject(argv[1]))
        return JS_ThrowTypeErrorNotAnObject(ctx);
    p = JS_VALUE_GET_OBJ(argv[1]);
    if (p->class_id == JS_CLASS_PROXY) {
        p->u.proxy_data->node_id = id;
        p->u.proxy_data->node_doc = t->doc;
    }
    return node_put(ctx, t, id, p, JS_ToBool(ctx, argv[2])) ? JS_EXCEPTION : JS_UNDEFINED;
}

/* A new wrapper for node 'id'. */
static JSValue node_make(JSContext *ctx, JSNodeTable *t, JSValueConst proto, uint32_t id, bool held)
{
    JSValue obj = JS_NewObjectProtoClass(ctx, proto, JS_CLASS_OBJECT);
    JSObject *p;
    JSProperty *pr;

    if (JS_IsException(obj))
        return obj;
    p = JS_VALUE_GET_OBJ(obj);
    pr = add_property(ctx, p, t->id_atom, JS_PROP_C_W_E);
    if (!pr)
        goto fail;
    pr->u.value = js_int32(id);
    pr = add_property(ctx, p, t->owner_atom, JS_PROP_C_W_E);
    if (!pr)
        goto fail;
    pr->u.value = js_int32(t->doc);
    if (node_put(ctx, t, id, p, held))
        goto fail;
    return obj;
 fail:
    JS_FreeValue(ctx, obj);
    return JS_EXCEPTION;
}

/* make(proto, id, held) */
static JSValue js_node_make(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    JSNodeTable *t;
    uint32_t id;

    if (!node_args(ctx, this_val, argv[1], &t, &id))
        return JS_EXCEPTION;
    return node_make(ctx, t, argv[0], id, JS_ToBool(ctx, argv[2]));
}

/* loose(): how many entries do not hold their wrapper */
static JSValue js_node_loose(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    JSNodeTable *t = JS_GetOpaque2(ctx, this_val, JS_CLASS_NODE_TABLE);
    return t ? js_uint32(t->loose) : JS_EXCEPTION;
}

/* bury(f): `f(list)` is called with the numbers whose wrappers died and that
   have no new one */
static JSValue js_node_bury(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    JSNodeTable *t = JS_GetOpaque2(ctx, this_val, JS_CLASS_NODE_TABLE);

    if (!t)
        return JS_EXCEPTION;
    set_value(ctx, &t->bury, js_dup(argv[0]));
    return JS_UNDEFINED;
}

static JSValue js_node_job(JSContext *ctx, int argc, JSValueConst *argv)
{
    JSNodeTable *t = JS_GetOpaque2(ctx, argv[0], JS_CLASS_NODE_TABLE);
    uint32_t *gone, i, n = 0, count;
    JSValue list, ret;

    if (!t)
        return JS_EXCEPTION;
    t->told = false;
    /* (A collection while the array is made may add to them.) */
    gone = t->gone;
    count = t->gone_count;
    t->gone = NULL;
    t->gone_count = t->gone_size = 0;
    list = JS_NewArray(ctx);
    for (i = 0; i < count && !JS_IsException(list); i++) {
        if (!node_at(t, gone[i]) &&
            JS_DefinePropertyValueUint32(ctx, list, n++, js_uint32(gone[i]), JS_PROP_C_W_E) < 0) {
            JS_FreeValue(ctx, list);
            list = JS_EXCEPTION;
        }
    }
    js_free(ctx, gone);
    if (JS_IsException(list))
        return list;
    ret = JS_Call(ctx, t->bury, JS_UNDEFINED, 1, vc(&list));
    JS_FreeValue(ctx, list);
    return ret;
}

/* event(object, key, state, name, getter): a new event object gets its state
   and the accessor `name`, which is listed, not configurable and only to read. */
static JSValue js_node_event(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    JSAtom key = JS_ValueToAtom(ctx, argv[1]), name = JS_ValueToAtom(ctx, argv[3]);
    int ret = -1;

    if (key != JS_ATOM_NULL && name != JS_ATOM_NULL &&
        JS_DefinePropertyValue(ctx, argv[0], key, js_dup(argv[2]), JS_PROP_C_W_E) >= 0) {
        ret = JS_DefineProperty(ctx, argv[0], name, JS_UNDEFINED, argv[4], JS_UNDEFINED,
                                JS_PROP_HAS_GET | JS_PROP_HAS_SET | JS_PROP_HAS_CONFIGURABLE |
                                JS_PROP_HAS_ENUMERABLE | JS_PROP_ENUMERABLE | JS_PROP_THROW);
    }
    JS_FreeAtom(ctx, key);
    JS_FreeAtom(ctx, name);
    return ret < 0 ? JS_EXCEPTION : JS_UNDEFINED;
}

/* own(object, name): the value of its own property if it is a plain one, else
   undefined; asks nobody (JS_MarkLateOwn()) */
static JSValue js_node_own(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    JSAtom name;
    JSProperty *pr;
    JSShapeProperty *prs;

    if (!JS_IsObject(argv[0]))
        return JS_UNDEFINED;
    name = JS_ValueToAtom(ctx, argv[1]);
    if (name == JS_ATOM_NULL)
        return JS_EXCEPTION;
    prs = find_own_property(&pr, JS_VALUE_GET_OBJ(argv[0]), name);
    JS_FreeAtom(ctx, name);
    if (!prs)
        return JS_UNDEFINED;
    if ((prs->flags & JS_PROP_TMASK) == JS_PROP_VARREF) {
        /* (a global variable or function) */
        JSValue v = *pr->u.var_ref->pvalue;
        return JS_IsUninitialized(v) ? JS_UNDEFINED : js_dup(v);
    }
    return prs->flags & JS_PROP_TMASK ? JS_UNDEFINED : js_dup(pr->u.value);
}

static const JSCFunctionListEntry js_node_table_funcs[] = {
    JS_CFUNC_DEF("get", 1, js_node_get),
    JS_CFUNC_MAGIC_DEF("held", 1, js_node_change, NODE_HELD),
    JS_CFUNC_MAGIC_DEF("hold", 1, js_node_change, NODE_HOLD),
    JS_CFUNC_MAGIC_DEF("loosen", 1, js_node_change, NODE_LOOSEN),
    JS_CFUNC_MAGIC_DEF("drop", 1, js_node_change, NODE_DROP),
    JS_CFUNC_DEF("put", 3, js_node_put),
    JS_CFUNC_DEF("make", 3, js_node_make),
    JS_CFUNC_DEF("loose", 0, js_node_loose),
    JS_CFUNC_DEF("bury", 1, js_node_bury),
    JS_CFUNC_DEF("event", 5, js_node_event),
    JS_CFUNC_DEF("own", 2, js_node_own),
};

/* The table of document `doc`, whose wrappers have their number and document
   under the symbols `id` and `owner`: an object without a prototype. */
JS_EXTERN JSValue JS_NewNodeTable(JSContext *ctx, uint32_t doc, JSValueConst id, JSValueConst owner);
JSValue JS_NewNodeTable(JSContext *ctx, uint32_t doc, JSValueConst id, JSValueConst owner)
{
    JSRuntime *rt = ctx->rt;
    JSNodeTable *t;
    JSValue obj;

    if (!JS_IsRegisteredClass(rt, JS_CLASS_NODE_TABLE) &&
        init_class_range(rt, js_node_table_class_def, JS_CLASS_NODE_TABLE,
                         countof(js_node_table_class_def)))
        return JS_EXCEPTION;
    obj = JS_NewObjectProtoClass(ctx, JS_NULL, JS_CLASS_NODE_TABLE);
    if (JS_IsException(obj))
        return obj;
    t = js_mallocz(ctx, sizeof(*t));
    if (!t)
        goto fail;
    t->doc = doc;
    t->ctx = JS_DupContext(ctx);
    t->object = JS_VALUE_GET_OBJ(obj);
    t->bury = JS_UNDEFINED;
    t->id_atom = JS_ValueToAtom(ctx, id);
    t->owner_atom = JS_ValueToAtom(ctx, owner);
    list_add_tail(&t->link, &rt->node_tables);
    JS_SetOpaqueInternal(obj, t);
    if (JS_SetPropertyFunctionList(ctx, obj, js_node_table_funcs, countof(js_node_table_funcs)))
        goto fail;
    return obj;
 fail:
    JS_FreeValue(ctx, obj);
    return JS_EXCEPTION;
}

/* What `make(proto, id, false)` of `table` gives. */
JS_EXTERN JSValue JS_NewNodeWrapper(JSContext *ctx, JSValueConst table, JSValueConst proto, uint32_t id);
JSValue JS_NewNodeWrapper(JSContext *ctx, JSValueConst table, JSValueConst proto, uint32_t id)
{
    JSNodeTable *t = JS_GetOpaque2(ctx, table, JS_CLASS_NODE_TABLE);
    return t ? node_make(ctx, t, proto, id, false) : JS_EXCEPTION;
}

/* The wrapper of node `id` in `table`, or undefined. */
JS_EXTERN JSValue JS_NodeWrapper(JSContext *ctx, JSValueConst table, uint32_t id);
JSValue JS_NodeWrapper(JSContext *ctx, JSValueConst table, uint32_t id)
{
    JSNodeTable *t = JS_GetOpaque(table, JS_CLASS_NODE_TABLE);
    JSObject *p = t ? node_at(t, id) : NULL;
    return p ? js_dup(JS_MKPTR(JS_TAG_OBJECT, p)) : JS_UNDEFINED;
}
