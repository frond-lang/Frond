// @include stdint.h
// @include stddef.h
// @include stdlib.h
// @binding __str_utf8_decode_at
    if (offset >= s_len) return -1;
    unsigned char c = (unsigned char)s_data[offset];
    uint32_t cp;
    if (c < 0x80) {
        cp = c;
    } else if ((c & 0xE0) == 0xC0) {
        if (offset + 1 >= s_len) return -1;
        cp = ((uint32_t)(c & 0x1F) << 6)
           | ((uint32_t)(s_data[offset + 1] & 0x3F));
    } else if ((c & 0xF0) == 0xE0) {
        if (offset + 2 >= s_len) return -1;
        cp = ((uint32_t)(c & 0x0F) << 12)
           | ((uint32_t)(s_data[offset + 1] & 0x3F) << 6)
           | ((uint32_t)(s_data[offset + 2] & 0x3F));
    } else if ((c & 0xF8) == 0xF0) {
        if (offset + 3 >= s_len) return -1;
        cp = ((uint32_t)(c & 0x07) << 18)
           | ((uint32_t)(s_data[offset + 1] & 0x3F) << 12)
           | ((uint32_t)(s_data[offset + 2] & 0x3F) << 6)
           | ((uint32_t)(s_data[offset + 3] & 0x3F));
    } else {
        return -1;
    }
    return (int64_t)cp;

// @binding __str_utf8_char_len_at
    if (offset >= s_len) return 0;
    unsigned char c = (unsigned char)s_data[offset];
    if (c < 0x80) return 1;
    else if ((c & 0xE0) == 0xC0) return 2;
    else if ((c & 0xF0) == 0xE0) return 3;
    else if ((c & 0xF8) == 0xF0) return 4;
    return 1;

// @binding __str_join_packed_into
    size_t pos = 0;
    size_t total = 0;
    size_t count = 0;
    while (pos + 4 <= blob_len) {
        uint32_t plen = (uint32_t)blob_data[pos]
                      | ((uint32_t)blob_data[pos + 1] << 8)
                      | ((uint32_t)blob_data[pos + 2] << 16)
                      | ((uint32_t)blob_data[pos + 3] << 24);
        pos += 4;
        if (pos + plen > blob_len) return -2;
        total += plen;
        count++;
        pos += plen;
    }
    if (count > 0 && sep_len > 0) total += sep_len * (count - 1);
    if (out_len < total) return -(int64_t)total;
    size_t w = 0;
    pos = 0;
    size_t idx = 0;
    while (pos + 4 <= blob_len) {
        uint32_t plen = (uint32_t)blob_data[pos]
                      | ((uint32_t)blob_data[pos + 1] << 8)
                      | ((uint32_t)blob_data[pos + 2] << 16)
                      | ((uint32_t)blob_data[pos + 3] << 24);
        pos += 4;
        if (idx > 0 && sep_len > 0) {
            for (size_t j = 0; j < sep_len; j++) out_data[w++] = (uint8_t)sep_data[j];
        }
        for (uint32_t j = 0; j < plen; j++) out_data[w++] = blob_data[pos + j];
        pos += plen;
        idx++;
    }
    return (int64_t)total;

// @binding __hash_key_str
    unsigned long long h = 14695981039346656037ULL;
    size_t i = 0;
    while (i < s_len) {
        unsigned char c = (unsigned char)s_data[i];
        if (c == '-' && i + 1 < s_len && (unsigned char)s_data[i + 1] == '0') {
            unsigned char next = (i + 2 < s_len) ? (unsigned char)s_data[i + 2] : 0;
            int is_digit = (next >= '0' && next <= '9');
            if (!is_digit && next != '.') {
                h = (h ^ (unsigned long long)'0') * 1099511628211ULL;
                i += 2;
                continue;
            }
        }
        h = (h ^ (unsigned long long)c) * 1099511628211ULL;
        i += 1;
    }
    return (uint64_t)h;

// @binding __fnv1a_str
    uint64_t h = 14695981039346656037ULL;
    for (size_t i = 0; i < s_len; i++) {
        h = (h ^ (unsigned char)s_data[i]) * 1099511628211ULL;
    }
    return h;

// @binding __fnv1a_bytes
    unsigned long long h = 14695981039346656037ULL;
    for (size_t i = 0; i < data_len; i++) {
        h = (h ^ (unsigned long long)data_data[i]) * 1099511628211ULL;
    }
    return (uint64_t)h;

// @binding __find_bytes
    if (needle_len == 0) return (int64_t)from;
    if (hay_len < needle_len) return -1;
    size_t last = hay_len - needle_len;
    if (from > last) return -1;
    for (size_t i = from; i <= last; i++) {
        size_t j = 0;
        while (j < needle_len && hay_data[i + j] == needle_data[j]) j++;
        if (j == needle_len) return (int64_t)i;
    }
    return -1;

// @binding __str_bytes_cmp
    size_t n = (x_len < y_len) ? x_len : y_len;
    for (size_t i = 0; i < n; i++) {
        unsigned char a = (unsigned char)x_data[i];
        unsigned char b = (unsigned char)y_data[i];
        if (a != b) return (a < b) ? -1 : 1;
    }
    if (x_len == y_len) return 0;
    return (x_len < y_len) ? -1 : 1;

// @binding __fp_parse_f64
    ok_data[0] = 0;
    if (s_len == 0) return 0.0;
    unsigned char c0 = (unsigned char)s_data[0];
    if (c0 == 32 || (c0 >= 9 && c0 <= 13)) return 0.0;
    char* end = 0;
    double v = strtod((const char*)s_data, &end);
    if (end == (char*)s_data) return 0.0;
    if ((size_t)(end - (char*)s_data) != s_len) return 0.0;
    if (v == v * 2.0 && v != 0.0) {
        size_t k = 0;
        if (s_data[k] == 43 || s_data[k] == 45) k++;
        char c1 = (char)s_data[k];
        if (c1 == 73 || c1 == 105 || c1 == 78 || c1 == 110) {
            ok_data[0] = 1;  /* inf/infinity/nan spelling */
        } else {
            ok_data[0] = 2;  /* decimal overflow past MAX */
        }
        return v;
    }
    ok_data[0] = 1;
    return v;

// @binding __fp_parse_f32
    ok_data[0] = 0;
    if (s_len == 0) return 0.0f;
    unsigned char c0 = (unsigned char)s_data[0];
    if (c0 == 32 || (c0 >= 9 && c0 <= 13)) return 0.0f;
    char* end = 0;
    float v = strtof((const char*)s_data, &end);
    if (end == (char*)s_data) return 0.0f;
    if ((size_t)(end - (char*)s_data) != s_len) return 0.0f;
    if (v == v * 2.0f && v != 0.0f) {
        size_t k = 0;
        if (s_data[k] == 43 || s_data[k] == 45) k++;
        char c1 = (char)s_data[k];
        if (c1 == 73 || c1 == 105 || c1 == 78 || c1 == 110) {
            ok_data[0] = 1;
        } else {
            ok_data[0] = 2;
        }
        return v;
    }
    ok_data[0] = 1;
    return v;

// @binding __fp_parse_f16
    ok_data[0] = 0;
    if (s_len == 0) return 0;
    unsigned char c0 = (unsigned char)s_data[0];
    if (c0 == 32 || (c0 >= 9 && c0 <= 13)) return 0;
    char* end = 0;
    double v = strtod((const char*)s_data, &end);
    if (end == (char*)s_data) return 0;
    if ((size_t)(end - (char*)s_data) != s_len) return 0;
    int spelled_inf = 0;
    if (v == v * 2.0 && v != 0.0) {
        size_t k = 0;
        if (s_data[k] == 43 || s_data[k] == 45) k++;
        char c1 = (char)s_data[k];
        if (c1 == 73 || c1 == 105 || c1 == 78 || c1 == 110) {
            spelled_inf = 1;
            ok_data[0] = 1;
        } else {
            ok_data[0] = 2;
            return 0;
        }
    } else {
        ok_data[0] = 1;
    }
    union { double d; uint64_t u; } cvt;
    cvt.d = v;
    uint64_t b = cvt.u;
    uint32_t sign = (uint32_t)(b >> 63) << 15;
    uint32_t be = (uint32_t)((b >> 52) & 0x7FF);
    uint64_t frac = b & 0xFFFFFFFFFFFFFULL;
    uint32_t h;
    if (be == 0x7FF) {
        h = (frac == 0) ? 0x7C00u : 0x7E00u;
    } else if (be == 0 && frac == 0) {
        h = 0;
    } else {
        int32_t e2;
        if (be == 0) {
            e2 = -1022;
            while (!(frac & (1ULL << 52))) { frac <<= 1; e2--; }
        } else {
            frac |= (1ULL << 52);
            e2 = be - 1023;
        }
        if (e2 >= -14) {
            uint64_t m = frac >> 42;
            uint64_t rem = frac & ((1ULL << 42) - 1);
            uint64_t half = 1ULL << 41;
            if (rem > half || (rem == half && (m & 1))) m++;
            if (m == (1ULL << 11)) { m >>= 1; e2++; }
            if (e2 > 15) {
                h = 0x7C00u;
            } else {
                h = ((uint32_t)(e2 + 15) << 10) | (uint32_t)(m & 0x3FF);
            }
        } else {
            int32_t sh = 28 - e2;
            if (sh > 63) {
                h = 0;
            } else {
                uint64_t m = frac >> sh;
                uint64_t rem = frac & ((1ULL << sh) - 1);
                uint64_t half = 1ULL << (sh - 1);
                if (rem > half || (rem == half && (m & 1))) m++;
                h = (uint32_t)m;
            }
        }
    }
    if (h == 0x7C00u && !spelled_inf) {
        ok_data[0] = 2;  /* overflowed binary16 to infinity */
        return 0;
    }
    return sign | h;

// @binding __fp_f128_from_bits
    out_data[0] = lo;
    out_data[1] = hi;
