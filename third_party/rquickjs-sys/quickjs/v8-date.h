/*
 * Lumen patch: Date.parse() as V8 has it, for the formats ECMA-262 leaves to
 * the implementation too. A port to C of V8's src/date/dateparser.h,
 * dateparser-inl.h and dateparser.cc.
 *
 * Copyright 2011 the V8 project authors. All rights reserved.
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted provided that the following conditions are
 * met:
 *
 *     * Redistributions of source code must retain the above copyright
 *       notice, this list of conditions and the following disclaimer.
 *     * Redistributions in binary form must reproduce the above
 *       copyright notice, this list of conditions and the following
 *       disclaimer in the documentation and/or other materials provided
 *       with the distribution.
 *     * Neither the name of Google Inc. nor the names of its
 *       contributors may be used to endorse or promote products derived
 *       from this software without specific prior written permission.
 *
 * THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
 * "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
 * LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
 * A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
 * OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
 * SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
 * LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
 * DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
 * THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
 * (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
 * OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
 *
 * Included by quickjs.c.
 *
 * A string that starts as an ISO date is one unless something else follows
 * the date; then, and for any other string, the legacy rules apply:
 * numbers, words and signs give what they seem to stand for, a number before
 * a ':' or after one is a part of the time, text in parentheses and unknown
 * words before the first number mean nothing.
 */

enum { VD_NONE = INT32_MAX, VD_MAX_DIGITS = 9 };

/* keywords are >= 0 */
enum {
    VD_INVALID_TOKEN = -6, VD_UNKNOWN, VD_SPACE, VD_NUMBER, VD_SYMBOL, VD_END,
    VD_WORD, VD_MONTH, VD_ZONE, VD_SEPARATOR, VD_AM_PM,
};

typedef struct {
    int tag, length, value;
} VDToken;

typedef struct {
    JSString *str;
    int index;
    uint32_t ch;
    VDToken next;
    int day[3], day_count, named_month;
    bool is_iso;
    int time[4], time_count, hour_offset;
    int sign, hour, minute; /* of the time zone */
} VDParser;

static inline bool vd_between(int x, int lo, int hi)
{
    return x >= lo && x <= hi;
}

static void vd_advance(VDParser *s)
{
    s->ch = s->index < s->str->len ? string_get(s->str, s->index) : 0;
    s->index++;
}

static inline bool vd_is_space(uint32_t c)
{
    return c != '\n' && c != '\r' && c != 0x2028 && c != 0x2029 && lre_is_space(c);
}

static VDToken vd_scan(VDParser *s)
{
    static const struct {
        char name[4];
        int8_t type, value;
    } words[] = {
        { "jan", VD_MONTH, 1 }, { "feb", VD_MONTH, 2 }, { "mar", VD_MONTH, 3 }, { "apr", VD_MONTH, 4 },
        { "may", VD_MONTH, 5 }, { "jun", VD_MONTH, 6 }, { "jul", VD_MONTH, 7 }, { "aug", VD_MONTH, 8 },
        { "sep", VD_MONTH, 9 }, { "oct", VD_MONTH, 10 }, { "nov", VD_MONTH, 11 }, { "dec", VD_MONTH, 12 },
        { "am", VD_AM_PM, 0 }, { "pm", VD_AM_PM, 12 },
        { "ut", VD_ZONE, 0 }, { "utc", VD_ZONE, 0 }, { "z", VD_ZONE, 0 }, { "gmt", VD_ZONE, 0 },
        { "cdt", VD_ZONE, -5 }, { "cst", VD_ZONE, -6 }, { "edt", VD_ZONE, -4 }, { "est", VD_ZONE, -5 },
        { "mdt", VD_ZONE, -6 }, { "mst", VD_ZONE, -7 }, { "pdt", VD_ZONE, -7 }, { "pst", VD_ZONE, -8 },
        { "t", VD_SEPARATOR, 0 },
    };
    VDToken t = { VD_UNKNOWN, 1, -1 };
    int start = s->index, i, n;

    if (s->ch == 0) {
        t.tag = VD_END;
    } else if (s->ch >= '0' && s->ch <= '9') {
        t.tag = VD_NUMBER;
        while (s->ch == '0')
            vd_advance(s);
        for (i = n = 0; s->ch >= '0' && s->ch <= '9'; i++, vd_advance(s))
            if (i < VD_MAX_DIGITS)
                n = n * 10 + s->ch - '0';
        t.value = n;
        t.length = s->index - start;
    } else if (s->ch == ':' || s->ch == '-' || s->ch == '+' || s->ch == '.' || s->ch == ')') {
        t.tag = VD_SYMBOL;
        t.value = s->ch;
        vd_advance(s);
    } else if (s->ch >= 'A' && !vd_is_space(s->ch)) {
        uint32_t word[3] = { 0, 0, 0 };
        for (n = 0; s->ch >= 'A' && !vd_is_space(s->ch); n++, vd_advance(s))
            if (n < 3)
                word[n] = s->ch | 0x20;
        t.tag = VD_WORD;
        t.length = n;
        t.value = 0;
        for (i = 0; i < countof(words); i++) {
            if (word[0] == (uint8_t)words[i].name[0] && word[1] == (uint8_t)words[i].name[1] &&
                (word[1] == 0 || word[2] == (uint8_t)words[i].name[2]) &&
                (n <= 3 || words[i].type == VD_MONTH)) {
                t.tag = words[i].type;
                t.value = words[i].value;
                break;
            }
        }
    } else if (lre_is_space(s->ch)) {
        t.tag = VD_SPACE;
        vd_advance(s);
    } else if (s->ch == '(') {
        n = 0;
        do {
            n += (s->ch == '(') - (s->ch == ')');
            vd_advance(s);
        } while (n > 0 && s->ch);
    } else {
        vd_advance(s);
    }
    return t;
}

static VDToken vd_take(VDParser *s)
{
    VDToken t = s->next;
    s->next = vd_scan(s);
    return t;
}

static bool vd_is_symbol(const VDToken *t, int symbol)
{
    return t->tag == VD_SYMBOL && t->value == symbol;
}

static bool vd_skip(VDParser *s, int symbol)
{
    if (!vd_is_symbol(&s->next, symbol))
        return false;
    vd_take(s);
    return true;
}

static bool vd_is_sign(const VDToken *t)
{
    return vd_is_symbol(t, '+') || vd_is_symbol(t, '-');
}

/* a number of 'length' digits from 'lo' to 'hi' */
static bool vd_is_field(const VDToken *t, int length, int lo, int hi)
{
    return t->tag == VD_NUMBER && t->length == length && vd_between(t->value, lo, hi);
}

static bool vd_is_z(const VDToken *t)
{
    return t->tag == VD_ZONE && t->length == 1 && t->value == 0;
}

static bool vd_add_day(VDParser *s, int n)
{
    if (s->day_count == 3)
        return false;
    s->day[s->day_count++] = n;
    return true;
}

static bool vd_add_time(VDParser *s, int n)
{
    if (s->time_count == 4)
        return false;
    s->time[s->time_count++] = n;
    return true;
}

static bool vd_add_last_time(VDParser *s, int n)
{
    if (!vd_add_time(s, n))
        return false;
    while (s->time_count < 4)
        s->time[s->time_count++] = 0;
    return true;
}

static bool vd_time_expects(VDParser *s, int n)
{
    return ((s->time_count == 1 || s->time_count == 2) && vd_between(n, 0, 59)) ||
        (s->time_count == 3 && vd_between(n, 0, 999));
}

static void vd_set_zone(VDParser *s, int hours)
{
    s->sign = hours < 0 ? -1 : 1;
    s->hour = hours * s->sign;
    s->minute = 0;
}

/* the fraction of a second in milliseconds */
static int vd_milliseconds(VDToken t)
{
    int n = t.value, length = t.length;
    if (length == 1)
        n *= 100;
    else if (length == 2)
        n *= 10;
    for (length = min_int(length, VD_MAX_DIGITS); length > 3; length--)
        n /= 10;
    return n;
}

/* Reads an ISO date. Returns the first token the legacy rules have to go on
   with, VD_END if all is read, or VD_INVALID_TOKEN. */
static VDToken vd_parse_iso(VDParser *s)
{
    static const VDToken invalid = { VD_INVALID_TOKEN, 0, -1 };
    bool is_24;

    if (vd_is_sign(&s->next)) {
        VDToken sign = vd_take(s);
        int year;
        if (s->next.tag != VD_NUMBER || s->next.length != 6)
            return sign;
        year = vd_take(s).value;
        if (sign.value == '-' && year == 0)
            return sign;
        vd_add_day(s, sign.value == '-' ? -year : year);
    } else if (s->next.tag == VD_NUMBER && s->next.length == 4) {
        vd_add_day(s, vd_take(s).value);
    } else {
        return vd_take(s);
    }
    if (vd_skip(s, '-')) {
        if (!vd_is_field(&s->next, 2, 1, 12))
            return vd_take(s);
        vd_add_day(s, vd_take(s).value);
        if (vd_skip(s, '-')) {
            if (!vd_is_field(&s->next, 2, 1, 31))
                return vd_take(s);
            vd_add_day(s, vd_take(s).value);
        }
    }
    if (s->next.tag != VD_SEPARATOR) {
        if (s->next.tag != VD_END)
            return vd_take(s);
    } else {
        vd_take(s);
        if (!vd_is_field(&s->next, 2, 0, 24))
            return invalid;
        is_24 = s->next.value == 24;
        vd_add_time(s, vd_take(s).value);
        if (!vd_skip(s, ':') || !vd_is_field(&s->next, 2, 0, is_24 ? 0 : 59))
            return invalid;
        vd_add_time(s, vd_take(s).value);
        if (vd_skip(s, ':')) {
            if (!vd_is_field(&s->next, 2, 0, is_24 ? 0 : 59))
                return invalid;
            vd_add_time(s, vd_take(s).value);
            if (vd_skip(s, '.')) {
                if (s->next.tag != VD_NUMBER || (is_24 && s->next.value > 0))
                    return invalid;
                vd_add_time(s, vd_milliseconds(vd_take(s)));
            }
        }
        if (vd_is_z(&s->next)) {
            vd_take(s);
            vd_set_zone(s, 0);
        } else if (vd_is_sign(&s->next)) {
            s->sign = vd_take(s).value == '+' ? 1 : -1;
            if (s->next.tag == VD_NUMBER && s->next.length == 4) {
                int n = vd_take(s).value;
                if (n / 100 > 23 || n % 100 > 59)
                    return invalid;
                s->hour = n / 100;
                s->minute = n % 100;
            } else {
                if (!vd_is_field(&s->next, 2, 0, 23))
                    return invalid;
                s->hour = vd_take(s).value;
                if (!vd_skip(s, ':') || !vd_is_field(&s->next, 2, 0, 59))
                    return invalid;
                s->minute = vd_take(s).value;
            }
        }
        if (s->next.tag != VD_END)
            return invalid;
    }
    /* a date without a time is in UTC */
    if (s->hour == VD_NONE && s->time_count == 0)
        vd_set_zone(s, 0);
    s->is_iso = true;
    return s->next;
}

static bool vd_write(VDParser *s, double fields[7], int *is_local)
{
    int year = 0, month, day, i;

    if (s->day_count < 1)
        return false;
    for (i = s->day_count; i < 3; i++)
        s->day[i] = 1;
    if (s->named_month != VD_NONE) {
        month = s->named_month;
        if (!vd_between(s->day[0], 1, 31)) { /* YMD */
            year = s->day[0];
            day = s->day[1];
        } else { /* DMY */
            day = s->day[0];
            year = s->day[1];
        }
    } else if (s->is_iso || !vd_between(s->day[0], 1, 31)) { /* YMD */
        year = s->day[0];
        month = s->day[1];
        day = s->day[2];
    } else { /* MDY */
        month = s->day[0];
        day = s->day[1];
        year = s->day[2];
    }
    if (!s->is_iso) {
        if (vd_between(year, 0, 49))
            year += 2000;
        else if (vd_between(year, 50, 99))
            year += 1900;
    }
    if (!vd_between(month, 1, 12) || !vd_between(day, 1, 31))
        return false;
    for (i = s->time_count; i < 4; i++)
        s->time[i] = 0;
    if (s->hour_offset != VD_NONE) {
        if (!vd_between(s->time[0], 0, 12))
            return false;
        s->time[0] = s->time[0] % 12 + s->hour_offset;
    }
    if (!vd_between(s->time[0], 0, 23) || !vd_between(s->time[1], 0, 59) ||
        !vd_between(s->time[2], 0, 59) || !vd_between(s->time[3], 0, 999)) {
        if (s->time[0] != 24 || (s->time[1] | s->time[2] | s->time[3]))
            return false;
    }
    fields[0] = year;
    fields[1] = month - 1;
    fields[2] = day;
    for (i = 0; i < 4; i++)
        fields[3 + i] = s->time[i];
    *is_local = s->sign == VD_NONE;
    if (!*is_local) {
        uint32_t seconds = (s->hour == VD_NONE ? 0 : s->hour) * 3600U +
            (s->minute == VD_NONE ? 0 : s->minute) * 60U;
        if (seconds > INT32_MAX)
            return false;
        fields[5] -= s->sign < 0 ? -(double)seconds : (double)seconds;
    }
    return true;
}

/* Fills 'fields' for set_date_fields(). Returns whether 'str' is a date. */
static bool vd_parse(JSString *str, double fields[7], int *is_local)
{
    VDParser st, *s = &st;
    VDToken t;
    bool has_number;

    memset(s, 0, sizeof(*s));
    s->str = str;
    s->named_month = s->hour_offset = s->sign = s->hour = s->minute = VD_NONE;
    vd_advance(s);
    s->next = vd_scan(s);

    t = vd_parse_iso(s);
    if (t.tag == VD_INVALID_TOKEN)
        return false;
    has_number = s->day_count > 0;
    for (; t.tag != VD_END; t = vd_take(s)) {
        if (t.tag == VD_NUMBER) {
            int n = t.value;
            has_number = true;
            if (vd_skip(s, ':')) {
                if (vd_skip(s, ':')) { /* "n::" is the hour */
                    if (s->time_count > 0)
                        return false;
                    vd_add_time(s, n);
                    vd_add_time(s, 0);
                } else { /* "n:" */
                    if (!vd_add_time(s, n))
                        return false;
                    if (vd_is_symbol(&s->next, '.'))
                        vd_take(s);
                }
            } else if (vd_skip(s, '.') && vd_time_expects(s, n)) {
                vd_add_time(s, n);
                if (s->next.tag != VD_NUMBER)
                    return false;
                vd_add_last_time(s, vd_milliseconds(vd_take(s)));
            } else if (s->hour != VD_NONE && s->minute == VD_NONE && vd_between(n, 0, 59)) {
                s->minute = n;
            } else if (vd_time_expects(s, n)) {
                vd_add_last_time(s, n);
                /* only these may follow a time */
                if (s->next.tag != VD_END && s->next.tag != VD_SPACE && !vd_is_z(&s->next) &&
                    !vd_is_sign(&s->next))
                    return false;
            } else {
                if (!vd_add_day(s, n))
                    return false;
                vd_skip(s, '-');
            }
        } else if (t.tag >= VD_WORD) {
            if (t.tag == VD_AM_PM && s->time_count > 0) {
                s->hour_offset = t.value;
            } else if (t.tag == VD_MONTH) {
                s->named_month = t.value;
                vd_skip(s, '-');
            } else if (t.tag == VD_ZONE && has_number) {
                vd_set_zone(s, t.value);
            } else if (has_number || s->next.tag == VD_NUMBER) {
                /* unknown words may only stand before the first number, and
                   not right before it */
                return false;
            }
        } else if (vd_is_sign(&t) && ((s->hour == 0 && s->minute == 0) || s->time_count > 0)) {
            /* the offset, UTC+hh:mm or hh:mm+hhmm */
            int n = 0, length = 0;
            s->sign = t.value == '-' ? -1 : 1;
            if (s->next.tag == VD_NUMBER) {
                VDToken number = vd_take(s);
                n = number.value;
                length = number.length;
            }
            has_number = true;
            if (vd_is_symbol(&s->next, ':')) {
                s->hour = n;
                s->minute = VD_NONE;
            } else if (length == 1 || length == 2) {
                s->hour = n;
                s->minute = 0;
            } else if (length == 3 || length == 4) {
                s->hour = n / 100;
                s->minute = n % 100;
            } else {
                return false;
            }
        } else if ((vd_is_sign(&t) || vd_is_symbol(&t, ')')) && has_number) {
            return false;
        }
    }
    return vd_write(s, fields, is_local);
}
