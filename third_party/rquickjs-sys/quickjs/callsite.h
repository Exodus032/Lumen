/*
 * Lumen patch: the expression an error is about, as V8 prints it
 * ("a.b(...).c is not a function").
 *
 * V8 parses the function's source again and prints the syntax tree around the
 * failing position (CallPrinter in src/ast/prettyprinter.cc). The source is
 * not always at hand here, so the bytecode is run symbolically up to the
 * failing instruction, with an expression in place of each value on the stack,
 * and the wanted one is printed by CallPrinter's rules. Nothing is recorded in
 * advance: errors that never happen cost nothing.
 *
 * Included by quickjs.c.
 */

enum {
    CS_VALUE, /* "(intermediate value)" */
    CS_CATCH, /* a catch offset */
    CS_NAME, /* a: atom */
    CS_THIS,
    CS_SUPER,
    CS_UNDEFINED,
    CS_NULL,
    CS_FALSE,
    CS_TRUE,
    CS_INT, /* a */
    CS_CONST, /* a: constant pool index */
    CS_STRING, /* a: atom */
    CS_REGEXP, /* a: the pattern, b: the compiled expression */
    CS_PROP, /* a: object, b: atom */
    CS_ELEM, /* a: object, b: key */
    CS_OPT, /* a, followed by `?.` */
    CS_CALL, /* a: callee */
    CS_NEW, /* a: callee */
    CS_UNARY, /* op, a */
    CS_POSTFIX, /* op, a */
    CS_BINARY, /* op, a, b */
    CS_LOGICAL, /* op, a, b */
    CS_LIST, /* a: element, b: the list before */
    CS_ARRAY, /* a: list, b: length */
    CS_HOLE,
    CS_SPREAD, /* a */
    CS_OBJECT, /* a: number of properties */
    CS_COND, /* a: number of operands */
    CS_TOSTRING, /* a: a template's substitution */
    CS_TEMPLATE, /* a: list of substitutions */
};

typedef struct {
    uint8_t kind;
    uint8_t op;
    int a, b;
} CSNode;

/* how a jump gets to its target */
enum { CS_JUMP, CS_JUMP_LOGICAL, CS_JUMP_CHAIN };

typedef struct {
    int pc;
    int next; /* in the hash table */
    int depth;
    int jumps;
    int stack; /* offset in 'saved' */
    uint8_t kind, op, seen, is_back;
} CSLabel;

typedef struct {
    JSContext *ctx;
    JSFunctionBytecode *b;
    CSNode *nodes;
    int node_count, node_size;
    int *stack;
    int depth, stack_size;
    CSLabel *labels;
    int label_count, label_size;
    int *saved;
    int saved_count, saved_size;
    int heads[256];
    int prev, prev2; /* the instructions before */
    int pc;
    bool is_second; /* `var {a} = b` runs b last and jumps back with it */
    bool failed;
    bool is_iterator; /* the error is that the expression is not iterable */
} CSState;

static int cs_node(CSState *s, int kind, int op, int a, int b)
{
    CSNode *n;
    if (js_resize_array(s->ctx, (void **)&s->nodes, sizeof(s->nodes[0]),
                        &s->node_size, s->node_count + 1)) {
        s->failed = true;
        return 0;
    }
    n = &s->nodes[s->node_count];
    n->kind = kind;
    n->op = op;
    n->a = a;
    n->b = b;
    return s->node_count++;
}

static void cs_push(CSState *s, int node)
{
    if (js_resize_array(s->ctx, (void **)&s->stack, sizeof(s->stack[0]),
                        &s->stack_size, s->depth + 1))
        s->failed = true;
    else
        s->stack[s->depth++] = node;
}

static int cs_pop(CSState *s)
{
    if (s->depth == 0) {
        s->failed = true;
        return 0;
    }
    return s->stack[--s->depth];
}

static int cs_top(CSState *s, int i)
{
    if (i >= s->depth) {
        s->failed = true;
        return 0;
    }
    return s->stack[s->depth - 1 - i];
}

static int cs_find_label(CSState *s, int pc)
{
    int i;
    for (i = s->heads[pc & 255]; i >= 0 && s->labels[i].pc != pc; i = s->labels[i].next)
        continue;
    return i;
}

/* a jump to 'pc' with the present stack and 'extra' more on it */
static void cs_jump(CSState *s, int pc, int kind, int op, int extra)
{
    int i, j;
    CSLabel *l;

    i = cs_find_label(s, pc);
    if (i >= 0) {
        l = &s->labels[i];
        /* `a || b || c`: the operands so far are the left one */
        if (kind == CS_JUMP_LOGICAL && l->kind == CS_JUMP_LOGICAL && !l->seen &&
            l->depth == s->depth && s->depth > 0 && l->op == op) {
            j = l->stack + l->depth - 1;
            s->saved[j] = cs_node(s, CS_LOGICAL, op, s->saved[j], cs_top(s, 0));
        } else if (!l->seen) {
            l->jumps++;
        }
        return;
    }
    if (js_resize_array(s->ctx, (void **)&s->labels, sizeof(s->labels[0]),
                        &s->label_size, s->label_count + 1) ||
        js_resize_array(s->ctx, (void **)&s->saved, sizeof(s->saved[0]),
                        &s->saved_size, s->saved_count + s->depth + extra)) {
        s->failed = true;
        return;
    }
    l = &s->labels[s->label_count];
    l->pc = pc;
    l->next = s->heads[pc & 255];
    s->heads[pc & 255] = s->label_count++;
    l->kind = kind;
    l->jumps = 1;
    l->op = op;
    l->seen = 0;
    l->is_back = pc <= s->pc;
    l->depth = s->depth + extra;
    l->stack = s->saved_count;
    for (i = 0; i < s->depth; i++)
        s->saved[s->saved_count++] = s->stack[i];
    for (; i < l->depth; i++)
        s->saved[s->saved_count++] = 0;
}

/* Arrives at a label. Returns whether the code there is reached. */
static bool cs_label(CSState *s, int pc, bool live)
{
    int i = cs_find_label(s, pc), top;
    CSLabel *l;

    if (i < 0)
        return live;
    l = &s->labels[i];
    l->seen = 1;
    if (!live) {
        s->depth = 0;
        for (i = 0; i < l->depth; i++)
            cs_push(s, s->saved[l->stack + i]);
        return true;
    }
    if (l->depth != s->depth || s->depth == 0)
        return true;
    top = s->saved[l->stack + l->depth - 1];
    if (l->is_back) {
        if (s->is_second && s->nodes[s->stack[s->depth - 1]].kind == CS_UNDEFINED)
            s->stack[s->depth - 1] = top;
        return true;
    }
    i = s->stack[s->depth - 1];
    if (top == i || l->kind == CS_JUMP_CHAIN)
        return true;
    if (l->kind == CS_JUMP_LOGICAL)
        i = cs_node(s, CS_LOGICAL, l->op, top, i);
    else /* `a ? b : c ? d : e` */
        i = cs_node(s, CS_COND, 0, l->jumps * 2 + 1, 0);
    s->stack[s->depth - 1] = i;
    return true;
}

static int cs_var(CSState *s, JSAtom name)
{
    JSAtomStruct *p;

    if (name == JS_ATOM_NULL || __JS_AtomIsTaggedInt(name))
        return 0;
    if (name == JS_ATOM_this)
        return cs_node(s, CS_THIS, 0, 0, 0);
    p = s->ctx->rt->atom_array[name];
    /* the names of the compiler's own variables are no identifiers */
    if (p->len == 0 || (!p->is_wide_char && (str8(p)[0] == '<' || str8(p)[0] == '.')))
        return 0;
    if (name == JS_ATOM__with_ || name == JS_ATOM_home_object || name == JS_ATOM_new_target ||
        name == JS_ATOM_this_active_func)
        return 0;
    return cs_node(s, CS_NAME, 0, name, 0);
}

static int cs_loc(CSState *s, int idx)
{
    JSFunctionBytecode *b = s->b;
    return b->vardefs ? cs_var(s, b->vardefs[b->arg_count + idx].var_name) : 0;
}

static int cs_arg(CSState *s, int idx)
{
    JSFunctionBytecode *b = s->b;
    return b->vardefs && idx < b->arg_count ? cs_var(s, b->vardefs[idx].var_name) : 0;
}

static int cs_var_ref(CSState *s, int idx)
{
    JSFunctionBytecode *b = s->b;
    return b->closure_var ? cs_var(s, b->closure_var[idx].var_name) : 0;
}

static int cs_const(CSState *s, int idx)
{
    return cs_node(s, CS_CONST, 0, idx, 0);
}

static int cs_prop(CSState *s, int obj, int key)
{
    if (s->nodes[key].kind == CS_STRING)
        return cs_node(s, CS_PROP, 0, obj, s->nodes[key].a);
    return cs_node(s, CS_ELEM, 0, obj, key);
}

static int cs_add(CSState *s, int a, int b)
{
    CSNode *na = &s->nodes[a], *nb = &s->nodes[b];
    int list;
    if (nb->kind == CS_TOSTRING) {
        list = cs_node(s, CS_LIST, 0, nb->a, na->kind == CS_TEMPLATE ? na->a : 0);
        return cs_node(s, CS_TEMPLATE, 0, list, 0);
    }
    if (na->kind == CS_TEMPLATE && nb->kind == CS_STRING)
        return a;
    if (na->kind == CS_INT && nb->kind == CS_INT && (int64_t)na->a + nb->a == (int32_t)((int64_t)na->a + nb->a))
        return cs_node(s, CS_INT, 0, na->a + nb->a, 0);
    return cs_node(s, CS_BINARY, OP_add, a, b);
}

/* appends to an array literal, at 'index' if that is an integer atom */
static int cs_array_add(CSState *s, int array, int value, int64_t index)
{
    int list = s->nodes[array].a, len = s->nodes[array].b;
    if (index >= 0 && __JS_AtomIsTaggedInt(index) && __JS_AtomToUInt32(index) < 100)
        for (; len < __JS_AtomToUInt32(index); len++)
            list = cs_node(s, CS_LIST, 0, cs_node(s, CS_HOLE, 0, 0, 0), list);
    return cs_node(s, CS_ARRAY, 0, cs_node(s, CS_LIST, 0, value, list), len + 1);
}

/* replaces the 'pops' values on top by those 'from' names, '0' being the top */
static void cs_permute(CSState *s, int pops, const char *from)
{
    int v[8], i;
    for (i = 0; i < pops; i++)
        v[i] = cs_pop(s);
    for (; *from; from++)
        cs_push(s, v[*from - '0']);
}

/* The value of an assignment prints as its target, `++a` as itself */
static void cs_assign(CSState *s, int target)
{
    int v = cs_top(s, 0);
    if (s->nodes[v].kind != CS_UNARY || (s->nodes[v].op != OP_inc && s->nodes[v].op != OP_dec)) {
        cs_pop(s);
        cs_push(s, target);
    }
}

/* the test of `a?.b`: what follows leaves undefined and jumps to the end */
static bool cs_is_chain_test(CSState *s, int pc)
{
    const uint8_t *code = s->b->byte_code_buf;
    int op = code[pc];
    if (op != OP_if_false && op != OP_if_false8)
        return false;
    pc += short_opcode_info(op).size;
    if (code[pc] != OP_drop)
        return false;
    while (pc < s->b->byte_code_len && code[pc] == OP_drop)
        pc++;
    return code[pc] == OP_undefined || code[pc] == OP_return_undef;
}

/* one instruction; returns whether the next one follows it */
static bool cs_step(CSState *s, int pc, bool *pchain)
{
    const uint8_t *p = s->b->byte_code_buf + pc;
    const JSOpCode *oi;
    int op = *p, n_pop, n_push, a, c, i, prev = s->prev;

    oi = &short_opcode_info(op);
    n_pop = oi->n_pop;
    n_push = oi->n_push;

    switch (op) {
    case OP_push_i32: cs_push(s, cs_node(s, CS_INT, 0, get_i32(p + 1), 0)); return true;
    case OP_push_i16: cs_push(s, cs_node(s, CS_INT, 0, get_i16(p + 1), 0)); return true;
    case OP_push_i8: cs_push(s, cs_node(s, CS_INT, 0, get_i8(p + 1), 0)); return true;
    case OP_push_minus1: case OP_push_0: case OP_push_1: case OP_push_2: case OP_push_3:
    case OP_push_4: case OP_push_5: case OP_push_6: case OP_push_7:
        cs_push(s, cs_node(s, CS_INT, 0, op - OP_push_0, 0));
        return true;
    case OP_push_const: cs_push(s, cs_const(s, get_u32(p + 1))); return true;
    case OP_push_const8: cs_push(s, cs_const(s, p[1])); return true;
    case OP_push_atom_value: cs_push(s, cs_node(s, CS_STRING, 0, get_u32(p + 1), 0)); return true;
    case OP_push_empty_string: cs_push(s, cs_node(s, CS_STRING, 0, JS_ATOM_empty_string, 0)); return true;
    case OP_undefined: cs_push(s, cs_node(s, CS_UNDEFINED, 0, 0, 0)); return true;
    case OP_null: cs_push(s, cs_node(s, CS_NULL, 0, 0, 0)); return true;
    case OP_push_false: cs_push(s, cs_node(s, CS_FALSE, 0, 0, 0)); return true;
    case OP_push_true: cs_push(s, cs_node(s, CS_TRUE, 0, 0, 0)); return true;
    case OP_push_this: cs_push(s, cs_node(s, CS_THIS, 0, 0, 0)); return true;
    case OP_object: cs_push(s, cs_node(s, CS_OBJECT, 0, 0, 0)); return true;
    case OP_catch:
        /* the handler finds the error in the place of the offset */
        cs_jump(s, pc + 1 + get_i32(p + 1), CS_JUMP, 0, 1);
        cs_push(s, cs_node(s, CS_CATCH, 0, 0, 0));
        return true;
    case OP_gosub:
        cs_jump(s, pc + 1 + get_i32(p + 1), CS_JUMP, 0, 1);
        return true;
    case OP_nip_catch:
        a = cs_pop(s);
        while (!s->failed && s->nodes[cs_pop(s)].kind != CS_CATCH)
            continue;
        cs_push(s, a);
        return true;

    case OP_nip: cs_permute(s, 2, "0"); return true;
    case OP_nip1: cs_permute(s, 3, "10"); return true;
    case OP_dup: cs_permute(s, 1, "00"); return true;
    case OP_dup1: cs_permute(s, 2, "110"); return true;
    case OP_dup2: cs_permute(s, 2, "1010"); return true;
    case OP_dup3: cs_permute(s, 3, "210210"); return true;
    case OP_insert2: cs_permute(s, 2, "010"); return true;
    case OP_insert3: cs_permute(s, 3, "0210"); return true;
    case OP_insert4: cs_permute(s, 4, "03210"); return true;
    case OP_perm3: cs_permute(s, 3, "120"); return true;
    case OP_perm4: cs_permute(s, 4, "1320"); return true;
    case OP_perm5: cs_permute(s, 5, "14320"); return true;
    case OP_swap: cs_permute(s, 2, "01"); return true;
    case OP_swap2: cs_permute(s, 4, "1032"); return true;
    case OP_rot3l: cs_permute(s, 3, "102"); return true;
    case OP_rot3r: cs_permute(s, 3, "021"); return true;
    case OP_rot4l: cs_permute(s, 4, "2103"); return true;
    case OP_rot5l: cs_permute(s, 5, "32104"); return true;

    case OP_get_loc:
    case OP_get_loc_check: cs_push(s, cs_loc(s, get_u16(p + 1))); return true;
    case OP_get_loc8: cs_push(s, cs_loc(s, p[1])); return true;
    case OP_get_loc0: case OP_get_loc1: case OP_get_loc2: case OP_get_loc3:
        cs_push(s, cs_loc(s, op - OP_get_loc0));
        return true;
    case OP_get_loc0_loc1:
        cs_push(s, cs_loc(s, 0));
        cs_push(s, cs_loc(s, 1));
        return true;
    case OP_get_arg: cs_push(s, cs_arg(s, get_u16(p + 1))); return true;
    case OP_get_arg0: case OP_get_arg1: case OP_get_arg2: case OP_get_arg3:
        cs_push(s, cs_arg(s, op - OP_get_arg0));
        return true;
    case OP_get_var_ref:
    case OP_get_var_ref_check: cs_push(s, cs_var_ref(s, get_u16(p + 1))); return true;
    case OP_get_var_ref0: case OP_get_var_ref1: case OP_get_var_ref2: case OP_get_var_ref3:
        cs_push(s, cs_var_ref(s, op - OP_get_var_ref0));
        return true;
    case OP_get_var:
    case OP_get_var_undef: cs_push(s, cs_var(s, get_u32(p + 1))); return true;

    /* the value of an assignment prints as its target */
    case OP_set_loc: cs_assign(s, cs_loc(s, get_u16(p + 1))); return true;
    case OP_set_loc8: cs_assign(s, cs_loc(s, p[1])); return true;
    case OP_set_loc0: case OP_set_loc1: case OP_set_loc2: case OP_set_loc3:
        cs_assign(s, cs_loc(s, op - OP_set_loc0));
        return true;
    case OP_set_arg: cs_assign(s, cs_arg(s, get_u16(p + 1))); return true;
    case OP_set_arg0: case OP_set_arg1: case OP_set_arg2: case OP_set_arg3:
        cs_assign(s, cs_arg(s, op - OP_set_arg0));
        return true;
    case OP_set_var_ref: cs_assign(s, cs_var_ref(s, get_u16(p + 1))); return true;
    case OP_set_var_ref0: case OP_set_var_ref1: case OP_set_var_ref2: case OP_set_var_ref3:
        cs_assign(s, cs_var_ref(s, op - OP_set_var_ref0));
        return true;
    case OP_put_var:
        if (prev == OP_dup) {
            cs_pop(s);
            cs_assign(s, cs_var(s, get_u32(p + 1)));
            return true;
        }
        break;
    case OP_put_field:
        cs_pop(s);
        a = cs_pop(s);
        if (prev == OP_insert2) {
            cs_pop(s);
            cs_push(s, cs_node(s, CS_PROP, 2, a, get_u32(p + 1)));
        }
        return true;
    case OP_put_array_el:
        cs_pop(s);
        a = cs_pop(s);
        c = cs_pop(s);
        if (prev == OP_insert3) {
            cs_pop(s);
            cs_push(s, cs_prop(s, c, a));
            s->nodes[s->stack[s->depth - 1]].op = 2;
        }
        return true;

    case OP_get_field:
        a = cs_pop(s);
        cs_push(s, cs_node(s, CS_PROP, 0, a, get_u32(p + 1)));
        return true;
    case OP_get_field2: /* 1: also where a pattern has another one */
        cs_push(s, cs_node(s, CS_PROP, 1, cs_top(s, 0), get_u32(p + 1)));
        return true;
    case OP_get_length:
        a = cs_pop(s);
        cs_push(s, cs_node(s, CS_PROP, 0, a, JS_ATOM_length));
        return true;
    case OP_get_array_el:
    case OP_get_private_field:
        a = cs_pop(s);
        c = cs_pop(s);
        cs_push(s, cs_prop(s, c, a));
        return true;
    case OP_get_array_el2:
        a = cs_pop(s);
        cs_push(s, cs_prop(s, cs_top(s, 0), a));
        s->nodes[s->stack[s->depth - 1]].op = 1;
        return true;
    case OP_get_super_value:
        a = cs_pop(s);
        cs_pop(s);
        cs_pop(s);
        cs_push(s, cs_prop(s, 0, a));
        return true;

    case OP_call0: case OP_call1: case OP_call2: case OP_call3:
        n_pop = op - OP_call0;
        goto call;
    case OP_call:
    case OP_tail_call:
    case OP_eval:
        n_pop = get_u16(p + 1);
    call:
        a = cs_top(s, n_pop);
        n_pop++;
        n_push = -1;
        break;
    case OP_call_method:
    case OP_tail_call_method:
        a = cs_top(s, get_u16(p + 1));
        n_pop = get_u16(p + 1) + 2;
        n_push = -1;
        break;
    case OP_apply:
        a = cs_top(s, 2);
        n_push = get_u16(p + 1) & 1 ? -2 : -1;
        break;
    case OP_apply_eval:
        a = cs_top(s, 1);
        n_push = -1;
        break;
    case OP_call_constructor:
        a = cs_top(s, get_u16(p + 1) + 1);
        n_pop = get_u16(p + 1) + 2;
        n_push = -2;
        break;
    case OP_array_from:
        for (n_pop = get_u16(p + 1), a = 0, i = n_pop - 1; i >= 0; i--)
            a = cs_node(s, CS_LIST, 0, cs_top(s, i), a);
        for (; n_pop > 0; n_pop--)
            cs_pop(s);
        cs_push(s, cs_node(s, CS_ARRAY, 0, a, get_u16(p + 1)));
        return true;
    case OP_append: /* array index spread -> array index */
        a = cs_node(s, CS_SPREAD, 0, cs_pop(s), 0);
        c = cs_pop(s);
        i = cs_pop(s);
        if (s->nodes[i].kind == CS_ARRAY)
            i = cs_array_add(s, i, a, -1);
        cs_push(s, i);
        cs_push(s, c);
        return true;
    case OP_define_array_el: /* array index value -> array index */
        a = cs_pop(s);
        c = cs_pop(s);
        i = cs_pop(s);
        if (s->nodes[i].kind == CS_ARRAY)
            i = cs_array_add(s, i, a, -1);
        else if (s->nodes[i].kind == CS_OBJECT)
            i = cs_node(s, CS_OBJECT, 0, s->nodes[i].a + 1, 0);
        cs_push(s, i);
        cs_push(s, c);
        return true;
    case OP_define_field:
    case OP_define_method:
    case OP_set_proto:
        a = cs_pop(s);
        i = cs_pop(s);
        if (s->nodes[i].kind == CS_ARRAY && op == OP_define_field)
            i = cs_array_add(s, i, a, get_u32(p + 1));
        else if (s->nodes[i].kind == CS_OBJECT)
            i = cs_node(s, CS_OBJECT, 0, s->nodes[i].a + 1, 0);
        cs_push(s, i);
        return true;
    case OP_copy_data_properties:
        a = s->depth - 1 - (p[1] & 3);
        if (a >= 0 && s->nodes[s->stack[a]].kind == CS_OBJECT)
            s->stack[a] = cs_node(s, CS_OBJECT, 0, s->nodes[s->stack[a]].a + 1, 0);
        return true;
    case OP_regexp:
        c = cs_pop(s);
        a = cs_pop(s);
        cs_push(s, cs_node(s, CS_REGEXP, 0, a, c));
        return true;
    case OP_to_propkey:
        a = cs_pop(s);
        cs_push(s, cs_node(s, CS_TOSTRING, 0, a, 0));
        return true;

    case OP_get_super:
        cs_pop(s);
        cs_push(s, cs_node(s, CS_SUPER, 0, 0, 0));
        return true;

    /* these return what they get */
    case OP_check_object: case OP_to_object: case OP_set_name: case OP_check_brand:
    case OP_set_home_object: case OP_set_name_computed: case OP_to_propkey2:
        return true;

    case OP_neg: case OP_plus: case OP_not: case OP_lnot: case OP_typeof: case OP_inc: case OP_dec:
        a = cs_pop(s);
        cs_push(s, cs_node(s, CS_UNARY, op, a, 0));
        return true;
    case OP_post_inc: case OP_post_dec:
        a = cs_pop(s);
        cs_push(s, cs_node(s, CS_POSTFIX, op, a, 0));
        cs_push(s, a);
        return true;
    case OP_add:
        c = cs_pop(s);
        a = cs_pop(s);
        cs_push(s, cs_add(s, a, c));
        return true;
    case OP_mul: case OP_div: case OP_mod: case OP_sub: case OP_shl: case OP_sar: case OP_shr:
    case OP_and: case OP_xor: case OP_or: case OP_pow: case OP_lt: case OP_lte: case OP_gt:
    case OP_gte: case OP_instanceof: case OP_in: case OP_eq: case OP_neq: case OP_strict_eq:
    case OP_strict_neq:
        c = cs_pop(s);
        a = cs_pop(s);
        if (s->nodes[a].kind == CS_INT && s->nodes[c].kind == CS_INT && (op == OP_sub || op == OP_mul)) {
            int64_t v = op == OP_sub ? (int64_t)s->nodes[a].a - s->nodes[c].a :
                (int64_t)s->nodes[a].a * s->nodes[c].a;
            if (v == (int32_t)v) {
                cs_push(s, cs_node(s, CS_INT, 0, v, 0));
                return true;
            }
        }
        cs_push(s, cs_node(s, CS_BINARY, op, a, c));
        return true;

    case OP_is_undefined_or_null:
        *pchain = cs_is_chain_test(s, pc + 1);
        if (*pchain) {
            a = cs_pop(s);
            cs_pop(s);
            cs_push(s, cs_node(s, CS_OPT, 0, a, 0));
            cs_push(s, 0);
            return true;
        }
        break;

    case OP_if_true: case OP_if_false: case OP_if_true8: case OP_if_false8: {
        int size = short_opcode_info(op).size, kind = CS_JUMP, test = 0;
        int target = pc + 1 + (size == 5 ? get_i32(p + 1) : get_i8(p + 1));
        if (*pchain) {
            *pchain = false;
        } else if (p[size] == OP_drop) {
            if (prev == OP_dup)
                kind = CS_JUMP_LOGICAL, test = op == OP_if_true || op == OP_if_true8 ? OP_or : OP_and;
            else if (prev == OP_is_undefined_or_null && s->prev2 == OP_dup)
                kind = CS_JUMP_LOGICAL, test = OP_is_undefined_or_null;
        }
        cs_pop(s);
        cs_jump(s, target, kind, test, 0);
        return true;
    }
    case OP_goto:
        cs_jump(s, pc + 1 + get_i32(p + 1), prev == OP_undefined ? CS_JUMP_CHAIN : CS_JUMP, 0, 0);
        return false;
    case OP_goto16:
        cs_jump(s, pc + 1 + get_i16(p + 1), prev == OP_undefined ? CS_JUMP_CHAIN : CS_JUMP, 0, 0);
        return false;
    case OP_goto8:
        cs_jump(s, pc + 1 + get_i8(p + 1), prev == OP_undefined ? CS_JUMP_CHAIN : CS_JUMP, 0, 0);
        return false;
    case OP_with_get_var: case OP_with_put_var: case OP_with_delete_var:
    case OP_with_make_ref: case OP_with_get_ref: case OP_with_get_ref_undef:
        a = op == OP_with_get_var ? cs_var(s, get_u32(p + 1)) : 0;
        n_push = op == OP_with_put_var ? 0 : op == OP_with_get_var || op == OP_with_delete_var ? 1 : 2;
        n_pop = op == OP_with_put_var ? 2 : 1;
        for (i = 0; i < n_pop; i++)
            c = cs_pop(s);
        for (i = 0; i < n_push; i++)
            cs_push(s, a);
        cs_jump(s, pc + 5 + get_i32(p + 5), CS_JUMP, 0, 0);
        for (i = 0; i < n_push; i++)
            cs_pop(s);
        if (op == OP_with_put_var)
            cs_push(s, c);
        return true;
    case OP_return: case OP_return_undef: case OP_return_async: case OP_throw:
    case OP_throw_error: case OP_ret:
        return false;
    default:
        break;
    }

    while (n_pop-- > 0)
        cs_pop(s);
    if (n_push < 0) {
        cs_push(s, cs_node(s, n_push == -1 ? CS_CALL : CS_NEW, 0, a, 0));
        return op != OP_tail_call && op != OP_tail_call_method;
    }
    while (n_push-- > 0)
        cs_push(s, 0);
    return true;
}

static const char *cs_op_name(int kind, int op)
{
    if (kind == CS_LOGICAL)
        return op == OP_or ? "||" : op == OP_and ? "&&" : "??";
    switch (op) {
    case OP_neg: case OP_sub: return "-";
    case OP_plus: case OP_add: return "+";
    case OP_not: return "~";
    case OP_lnot: return "!";
    case OP_typeof: return "typeof ";
    case OP_inc: case OP_post_inc: return "++";
    case OP_dec: case OP_post_dec: return "--";
    case OP_mul: return "*";
    case OP_div: return "/";
    case OP_mod: return "%";
    case OP_shl: return "<<";
    case OP_sar: return ">>";
    case OP_shr: return ">>>";
    case OP_and: return "&";
    case OP_xor: return "^";
    case OP_or: return "|";
    case OP_pow: return "**";
    case OP_lt: return "<";
    case OP_lte: return "<=";
    case OP_gt: return ">";
    case OP_gte: return ">=";
    case OP_instanceof: return "instanceof";
    case OP_in: return "in";
    case OP_eq: return "==";
    case OP_neq: return "!=";
    case OP_strict_eq: return "===";
    case OP_strict_neq: return "!==";
    default: return "";
    }
}

static void cs_put_atom(CSState *s, DynBuf *d, JSAtom atom)
{
    const char *str = JS_AtomToCString(s->ctx, atom);
    if (str)
        dbuf_putstr(d, str);
    JS_FreeCString(s->ctx, str);
}

static void cs_print(CSState *s, DynBuf *d, int node, int level)
{
    CSNode *n = &s->nodes[node];
    int i, count;

    if (level > 200) {
        dbuf_putstr(d, "(intermediate value)");
        return;
    }
    switch (n->kind) {
    case CS_NAME: cs_put_atom(s, d, n->a); break;
    case CS_HOLE: break;
    case CS_THIS: dbuf_putstr(d, "this"); break;
    case CS_SUPER: dbuf_putstr(d, "super"); break;
    case CS_UNDEFINED: dbuf_putstr(d, "undefined"); break;
    case CS_NULL: dbuf_putstr(d, "null"); break;
    case CS_FALSE: dbuf_putstr(d, "false"); break;
    case CS_TRUE: dbuf_putstr(d, "true"); break;
    case CS_INT: dbuf_printf(d, "%d", n->a); break;
    case CS_STRING:
        dbuf_putc(d, '"');
        cs_put_atom(s, d, n->a);
        dbuf_putc(d, '"');
        break;
    case CS_CONST: {
        JSValueConst v = s->b->cpool[n->a];
        const char *str;
        bool quote = JS_IsString(v);
        if (!quote && !JS_IsNumber(v) && !JS_IsBigInt(v))
            goto value;
        str = JS_ToCString(s->ctx, v);
        if (str)
            dbuf_printf(d, quote ? "\"%s\"" : "%s", str);
        JS_FreeCString(s->ctx, str);
        break;
    }
    case CS_PROP:
        cs_print(s, d, n->a, level + 1);
        dbuf_putstr(d, s->nodes[n->a].kind == CS_OPT ? "?." : ".");
        cs_put_atom(s, d, n->b);
        break;
    case CS_ELEM:
        cs_print(s, d, n->a, level + 1);
        dbuf_putstr(d, s->nodes[n->a].kind == CS_OPT ? "?.[" : "[");
        cs_print(s, d, n->b, level + 1);
        dbuf_putc(d, ']');
        break;
    case CS_OPT: cs_print(s, d, n->a, level + 1); break;
    case CS_CALL:
        cs_print(s, d, n->a, level + 1);
        if (!s->is_iterator)
            dbuf_putstr(d, "(...)");
        break;
    case CS_NEW:
        if (!s->is_iterator)
            goto value;
        cs_print(s, d, n->a, level + 1);
        break;
    case CS_UNARY:
        dbuf_putc(d, '(');
        dbuf_putstr(d, cs_op_name(n->kind, n->op));
        cs_print(s, d, n->a, level + 1);
        dbuf_putc(d, ')');
        break;
    case CS_POSTFIX:
        dbuf_putc(d, '(');
        cs_print(s, d, n->a, level + 1);
        dbuf_putstr(d, cs_op_name(n->kind, n->op));
        dbuf_putc(d, ')');
        break;
    case CS_BINARY:
    case CS_LOGICAL: {
        /* `a + b + c` is one operation */
        int first = node, depth = 0;
        while (s->nodes[s->nodes[first].a].kind == n->kind && s->nodes[s->nodes[first].a].op == n->op &&
               n->op != OP_pow && depth < 200)
            first = s->nodes[first].a, depth++;
        dbuf_putc(d, '(');
        cs_print(s, d, s->nodes[first].a, level + 1);
        for (; depth >= 0; depth--) {
            for (i = 0, first = node; i < depth; i++)
                first = s->nodes[first].a;
            dbuf_printf(d, " %s ", cs_op_name(n->kind, n->op));
            cs_print(s, d, s->nodes[first].b, level + 1);
        }
        dbuf_putc(d, ')');
        break;
    }
    case CS_LIST:
        if (n->b) {
            cs_print(s, d, n->b, level + 1);
            if (n->op != ' ')
                dbuf_putc(d, ',');
        }
        cs_print(s, d, n->a, level + 1);
        break;
    case CS_ARRAY:
        dbuf_putc(d, '[');
        if (n->a)
            cs_print(s, d, n->a, level + 1);
        dbuf_putc(d, ']');
        break;
    case CS_SPREAD:
        dbuf_putstr(d, "(...");
        cs_print(s, d, n->a, level + 1);
        dbuf_putc(d, ')');
        break;
    case CS_TEMPLATE:
        for (count = 0, i = n->a; i && count < 200; i = s->nodes[i].b)
            count++;
        for (; count > 0; count--) {
            int k = n->a;
            for (i = 1; i < count; i++)
                k = s->nodes[k].b;
            cs_print(s, d, s->nodes[k].a, level + 1);
        }
        break;
    case CS_TOSTRING: cs_print(s, d, n->a, level + 1); break;
    case CS_OBJECT:
        dbuf_putc(d, '{');
        for (i = 0; i < n->a && i < 100; i++)
            dbuf_putstr(d, "(intermediate value)");
        dbuf_putc(d, '}');
        break;
    case CS_COND:
        for (i = 0; i < n->a; i++)
            dbuf_putstr(d, "(intermediate value)");
        break;
    case CS_REGEXP: {
        CSNode *b = &s->nodes[n->a];
        if (b->kind != CS_CONST)
            goto value;
        dbuf_putc(d, '/');
        {
            const char *str = JS_ToCString(s->ctx, s->b->cpool[b->a]);
            if (str)
                dbuf_putstr(d, str);
            JS_FreeCString(s->ctx, str);
        }
        dbuf_putc(d, '/');
        b = &s->nodes[n->b];
        if (b->kind == CS_CONST && JS_IsString(s->b->cpool[b->a])) {
            /* the flags are in the compiled expression */
            int flags = lre_get_flags(str8(JS_VALUE_GET_STRING(s->b->cpool[b->a])));
            const char *names = "gimsuyvd";
            const int bits[] = { LRE_FLAG_GLOBAL, LRE_FLAG_IGNORECASE, LRE_FLAG_MULTILINE,
                LRE_FLAG_DOTALL, LRE_FLAG_UNICODE, LRE_FLAG_STICKY, LRE_FLAG_UNICODE_SETS,
                LRE_FLAG_INDICES };
            static const uint8_t order[] = { 7, 0, 1, 2, 3, 4, 6, 5 };
            for (i = 0; i < 8; i++)
                if (flags & bits[order[i]])
                    dbuf_putc(d, names[order[i]]);
        }
        break;
    }
    default:
    value:
        dbuf_putstr(d, "(intermediate value)");
        break;
    }
}

typedef struct {
    bool is_call; /* the expression is a call (or `new`) */
    bool is_unknown; /* it is only "(intermediate value)" */
    bool is_property;
    int prev_op; /* before the failing instruction */
    bool is_nested; /* it is what a pattern in a pattern takes apart */
    bool is_parenthesized; /* `(0, a.b)()` */
} CSInfo;

/* The instruction the innermost frame runs, if it runs page code; its offset
   goes to '*ppc'. */
static int js_current_op(JSContext *ctx, JSFunctionBytecode **pb, int *ppc)
{
    JSStackFrame *sf = ctx->rt->current_stack_frame;
    JSFunctionBytecode *b;
    int pc = 0, op = -1, end;

    if (!sf || !sf->cur_pc || !(b = JS_GetFunctionBytecode(sf->cur_func)) || b->is_platform)
        return -1;
    end = sf->cur_pc - b->byte_code_buf;
    if (end > b->byte_code_len)
        return -1;
    while (pc < end) {
        op = b->byte_code_buf[pc];
        *ppc = pc;
        pc += short_opcode_info(op).size;
    }
    *pb = b;
    return op;
}

/* The expression 'depth' values below the top of the stack before the running
   instruction, or NULL. */
static char *js_call_site(JSContext *ctx, JSFunctionBytecode *b, int target, int depth,
                          bool is_iterator, CSInfo *info)
{
    CSState st, *s = &st;
    DynBuf d;
    char *ret = NULL;
    int pc, node, pass;
    bool live, chain;

    memset(s, 0, sizeof(*s));
    s->ctx = ctx;
    s->b = b;
    s->is_iterator = is_iterator;
    memset(s->heads, 0xff, sizeof(s->heads));
    info->is_call = info->is_nested = info->is_parenthesized = false;
    cs_node(s, CS_VALUE, 0, 0, 0); /* node 0 */
    /* once more for each region reached only by jumps back */
    for (pass = 0; pass < 8 && !s->failed; pass++) {
        s->depth = 0;
        live = true;
        chain = false;
        for (pc = 0; pc < target && !s->failed; pc += short_opcode_info(b->byte_code_buf[pc]).size) {
            s->pc = pc;
            live = cs_label(s, pc, live);
            if (live)
                live = cs_step(s, pc, &chain);
            s->prev2 = s->prev;
            s->prev = b->byte_code_buf[pc];
        }
        s->pc = target;
        if (s->failed)
            break;
        if (cs_label(s, target, live)) {
            if (s->is_second || cs_top(s, depth) == 0 || s->failed ||
                s->nodes[cs_top(s, depth)].kind != CS_UNDEFINED || b->byte_code_buf[target] == OP_append)
                break;
            s->is_second = true;
        }
        /* go on after the target: a jump back to it comes later */
        for (live = false; pc < b->byte_code_len && !s->failed;
             pc += short_opcode_info(b->byte_code_buf[pc]).size) {
            s->pc = pc;
            live = cs_label(s, pc, live);
            if (live)
                live = cs_step(s, pc, &chain);
            s->prev2 = s->prev;
            s->prev = b->byte_code_buf[pc];
        }
    }
    if (!s->failed && pass < 8) {
        node = cs_top(s, depth);
        if (!s->failed) {
            CSNode *n = &s->nodes[node];
            info->is_call = n->kind == CS_CALL || n->kind == CS_NEW;
            info->is_unknown = node == 0;
            info->is_property = n->kind == CS_PROP || n->kind == CS_ELEM;
            info->prev_op = s->prev;
            info->is_nested = (n->kind == CS_PROP || n->kind == CS_ELEM) && n->op == 1;
            js_dbuf_init(ctx, &d);
            /* a call without `this` of a property: `(0, a.b)()` */
            info->is_parenthesized = !is_iterator && (n->kind == CS_PROP || n->kind == CS_ELEM) && n->op == 0;
            cs_print(s, &d, node, 0);
            dbuf_putc(&d, '\0');
            if (dbuf_error(&d))
                dbuf_free(&d);
            else
                ret = (char *)d.buf;
        }
    }
    js_free(ctx, s->nodes);
    js_free(ctx, s->stack);
    js_free(ctx, s->labels);
    js_free(ctx, s->saved);
    return ret;
}
