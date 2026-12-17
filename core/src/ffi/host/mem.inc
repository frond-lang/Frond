// @include string.h
// @include stdio.h
// @include stdlib.h
// @binding __mem_fill
    memset(buf_data, byte, buf_len);

// @binding __mem_copy
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, count);

// @binding __mem_equal
    if (a_len != b_len) return 0;
    return memcmp(a_data, b_data, a_len) == 0 ? 1 : 0;

// @binding __mem_swap
    if (i >= buf_len || j >= buf_len) {
        fprintf(stderr, "mem.swap: index %llu or %llu out of bounds (len %llu)\n",
                (unsigned long long)i, (unsigned long long)j,
                (unsigned long long)buf_len);
        abort();
    }
    uint8_t t = buf_data[i];
    buf_data[i] = buf_data[j];
    buf_data[j] = t;

// @binding __mem_reverse
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        uint8_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_compare_u8
    size_t n = a_len < b_len ? a_len : b_len;
    int rc = memcmp(a_data, b_data, n);
    if (rc != 0) return rc < 0 ? -1 : 1;
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_index_of_u8
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] && memcmp(hay_data + i, needle_data, needle_len) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_fill_i8
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_i16
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_i32
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_i64
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_u16
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_u32
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_u64
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_isize
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_usize
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_f32
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_fill_f64
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_reverse_i8
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        int8_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_i16
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        int16_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_i32
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        int32_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_i64
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        int64_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_u16
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        uint16_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_u32
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        uint32_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_u64
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        uint64_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_isize
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        int64_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_usize
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        size_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_f32
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        float t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_f64
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        double t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_copy_i8
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(int8_t));

// @binding __mem_copy_i16
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(int16_t));

// @binding __mem_copy_i32
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(int32_t));

// @binding __mem_copy_i64
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(int64_t));

// @binding __mem_copy_u16
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(uint16_t));

// @binding __mem_copy_u32
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(uint32_t));

// @binding __mem_copy_u64
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(uint64_t));

// @binding __mem_copy_isize
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(int64_t));

// @binding __mem_copy_usize
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(size_t));

// @binding __mem_copy_f32
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(float));

// @binding __mem_copy_f64
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove(dst_data + dst_at, src_data + src_at, (size_t)count * sizeof(double));

// @binding __mem_compare_i8
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_i16
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_i32
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_i64
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_u16
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_u32
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_u64
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_isize
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_usize
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_f32
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_f64
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_index_of_i8
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(int8_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_i16
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(int16_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_i32
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(int32_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_i64
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(int64_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_u16
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(uint16_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_u32
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(uint32_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_u64
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(uint64_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_isize
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(int64_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_usize
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        if (hay_data[i] == needle_data[0] &&
            memcmp(hay_data + i, needle_data, (size_t)needle_len * sizeof(size_t)) == 0) {
            return (int64_t)i;
        }
    }
    return -1;

// @binding __mem_index_of_f32
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        size_t j = 0;
        while (j < needle_len && hay_data[i + j] == needle_data[j]) j++;
        if (j == needle_len) return (int64_t)i;
    }
    return -1;

// @binding __mem_index_of_f64
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        size_t j = 0;
        while (j < needle_len && hay_data[i + j] == needle_data[j]) j++;
        if (j == needle_len) return (int64_t)i;
    }
    return -1;

// @binding __mem_fill_bool
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = (uint8_t)(v ? 1 : 0);

// @binding __mem_fill_char
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = v;

// @binding __mem_reverse_bool
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        uint8_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_reverse_char
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        uint32_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_copy_bool
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove((unsigned char*)dst_data + dst_at * 1,
            (const unsigned char*)src_data + src_at * 1,
            (size_t)count * 1);

// @binding __mem_copy_char
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove((unsigned char*)dst_data + dst_at * 4,
            (const unsigned char*)src_data + src_at * 4,
            (size_t)count * 4);

// @binding __mem_compare_bool
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_char
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        if (a_data[k] < b_data[k]) return -1;
        if (a_data[k] > b_data[k]) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_index_of_bool
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    size_t nb = (size_t)needle_len * 1;
    const unsigned char* hp = (const unsigned char*)hay_data;
    const unsigned char* np = (const unsigned char*)needle_data;
    for (size_t i = 0; i <= last; i++) {
        if (memcmp(hp + i * 1, np, nb) == 0) return (int64_t)i;
    }
    return -1;

// @binding __mem_index_of_char
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    size_t nb = (size_t)needle_len * 4;
    const unsigned char* hp = (const unsigned char*)hay_data;
    const unsigned char* np = (const unsigned char*)needle_data;
    for (size_t i = 0; i <= last; i++) {
        if (memcmp(hp + i * 4, np, nb) == 0) return (int64_t)i;
    }
    return -1;

// @binding __mem_fill_i128
    if (buf_len == 0 || pattern_len == 0) return;
    const uint64_t lo = pattern_data[0];
    const uint64_t hi = pattern_data[1];
    for (size_t k = 0; k < buf_len; k++) {
        buf_data[2 * k] = lo;
        buf_data[2 * k + 1] = hi;
    }

// @binding __mem_fill_u128
    if (buf_len == 0 || pattern_len == 0) return;
    const uint64_t lo = pattern_data[0];
    const uint64_t hi = pattern_data[1];
    for (size_t k = 0; k < buf_len; k++) {
        buf_data[2 * k] = lo;
        buf_data[2 * k + 1] = hi;
    }

// @binding __mem_fill_f128
    if (buf_len == 0 || pattern_len == 0) return;
    const uint64_t lo = pattern_data[0];
    const uint64_t hi = pattern_data[1];
    for (size_t k = 0; k < buf_len; k++) {
        buf_data[2 * k] = lo;
        buf_data[2 * k + 1] = hi;
    }

// @binding __mem_reverse_i128
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        for (size_t w = 0; w < 2; w++) {
            uint64_t t = buf_data[i * 2 + w];
            buf_data[i * 2 + w] = buf_data[j * 2 + w];
            buf_data[j * 2 + w] = t;
        }
        i++;
    }

// @binding __mem_reverse_u128
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        for (size_t w = 0; w < 2; w++) {
            uint64_t t = buf_data[i * 2 + w];
            buf_data[i * 2 + w] = buf_data[j * 2 + w];
            buf_data[j * 2 + w] = t;
        }
        i++;
    }

// @binding __mem_reverse_f128
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        for (size_t w = 0; w < 2; w++) {
            uint64_t t = buf_data[i * 2 + w];
            buf_data[i * 2 + w] = buf_data[j * 2 + w];
            buf_data[j * 2 + w] = t;
        }
        i++;
    }

// @binding __mem_copy_i128
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove((unsigned char*)dst_data + dst_at * 16,
            (const unsigned char*)src_data + src_at * 16,
            (size_t)count * 16);

// @binding __mem_copy_u128
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove((unsigned char*)dst_data + dst_at * 16,
            (const unsigned char*)src_data + src_at * 16,
            (size_t)count * 16);

// @binding __mem_copy_f128
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove((unsigned char*)dst_data + dst_at * 16,
            (const unsigned char*)src_data + src_at * 16,
            (size_t)count * 16);

// @binding __mem_compare_i128
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        int64_t ah = (int64_t)a_data[2 * k + 1]; int64_t bh = (int64_t)b_data[2 * k + 1];
        if (ah != bh) return ah < bh ? -1 : 1;
        uint64_t alo = a_data[2 * k];
        uint64_t blo = b_data[2 * k];
        if (alo != blo) return alo < blo ? -1 : 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_u128
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        uint64_t ah = a_data[2 * k + 1]; uint64_t bh = b_data[2 * k + 1];
        if (ah != bh) return ah < bh ? -1 : 1;
        uint64_t alo = a_data[2 * k];
        uint64_t blo = b_data[2 * k];
        if (alo != blo) return alo < blo ? -1 : 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_compare_f128
    #define FROND_K128(hi, lo, kh, kl) do {         if ((hi) >> 63) { kh = ~(hi); kl = ~(lo); }         else { kh = (hi) | 0x8000000000000000ULL; kl = (lo); }     } while (0)
    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        uint64_t ah0, al0, bh0, bl0;
        FROND_K128(a_data[2 * k + 1], a_data[2 * k], ah0, al0);
        FROND_K128(b_data[2 * k + 1], b_data[2 * k], bh0, bl0);
        if (ah0 != bh0) return ah0 < bh0 ? -1 : 1;
        if (al0 != bl0) return al0 < bl0 ? -1 : 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;
    #undef FROND_K128

// @binding __mem_index_of_i128
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    size_t nb = (size_t)needle_len * 16;
    const unsigned char* hp = (const unsigned char*)hay_data;
    const unsigned char* np = (const unsigned char*)needle_data;
    for (size_t i = 0; i <= last; i++) {
        if (memcmp(hp + i * 16, np, nb) == 0) return (int64_t)i;
    }
    return -1;

// @binding __mem_index_of_u128
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    size_t nb = (size_t)needle_len * 16;
    const unsigned char* hp = (const unsigned char*)hay_data;
    const unsigned char* np = (const unsigned char*)needle_data;
    for (size_t i = 0; i <= last; i++) {
        if (memcmp(hp + i * 16, np, nb) == 0) return (int64_t)i;
    }
    return -1;

// @binding __mem_index_of_f128
    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        size_t j = 0;
        while (j < needle_len) {
            uint64_t alo = hay_data[2 * (i + j)], ahi = hay_data[2 * (i + j) + 1];
            uint64_t blo = needle_data[2 * j], bhi = needle_data[2 * j + 1];
            int eq;
            if (ahi == bhi && alo == blo) {
                /* identical bits: numeric equal unless NaN (exponent all ones + nonzero mantissa) */
                eq = !((ahi & 0x7FFF000000000000ULL) == 0x7FFF000000000000ULL &&
                       (((ahi & 0x0000FFFFFFFFFFFFULL) != 0) || alo != 0));
            } else {
                /* different bits: numeric equal only across the two zero signs */
                eq = ((ahi & 0x7FFFFFFFFFFFFFFFULL) == 0 && alo == 0 &&
                      (bhi & 0x7FFFFFFFFFFFFFFFULL) == 0 && blo == 0);
            }
            if (!eq) break;
            j++;
        }
        if (j == needle_len) return (int64_t)i;
    }
    return -1;

// @binding __mem_fill_f16
    if (buf_len == 0 || pattern_len == 0) return;
    const uint16_t p = pattern_data[0];
    for (size_t k = 0; k < buf_len; k++) buf_data[k] = p;

// @binding __mem_reverse_f16
    size_t i = 0;
    size_t j = buf_len;
    while (j > i + 1) {
        j--;
        uint16_t t = buf_data[i];
        buf_data[i] = buf_data[j];
        buf_data[j] = t;
        i++;
    }

// @binding __mem_copy_f16
    if (count == 0) return;
    if (dst_at > dst_len || count > dst_len - dst_at) {
        fprintf(stderr, "mem.copy: destination range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)dst_at, (unsigned long long)(dst_at + count),
                (unsigned long long)dst_len);
        abort();
    }
    if (src_at > src_len || count > src_len - src_at) {
        fprintf(stderr, "mem.copy: source range [%llu, %llu) out of bounds (len %llu)\n",
                (unsigned long long)src_at, (unsigned long long)(src_at + count),
                (unsigned long long)src_len);
        abort();
    }
    memmove((unsigned char*)dst_data + dst_at * 2,
            (const unsigned char*)src_data + src_at * 2,
            (size_t)count * 2);

// @binding __mem_compare_f16
#define FROND_H2F(h, outf) do { \
    uint32_t sgn_ = (uint32_t)((h) >> 15); \
    uint32_t ex_ = (uint32_t)(((h) >> 10) & 0x1F); \
    uint32_t mn_ = (uint32_t)((h) & 0x3FF); \
    uint32_t b_; \
    if (ex_ == 0) { \
        if (mn_ == 0) { b_ = sgn_ << 31; } \
        else { uint32_t e_ = 113; while ((mn_ & 0x400) == 0) { mn_ <<= 1; e_--; } mn_ &= 0x3FF; b_ = (sgn_ << 31) | (e_ << 23) | (mn_ << 13); } \
    } else if (ex_ == 0x1F) { b_ = (sgn_ << 31) | 0x7F800000u | (mn_ << 13); } \
    else { b_ = (sgn_ << 31) | ((ex_ + 112) << 23) | (mn_ << 13); } \
    memcpy(&(outf), &b_, 4); \
} while (0)

    size_t n = a_len < b_len ? a_len : b_len;
    for (size_t k = 0; k < n; k++) {
        float x, y;
        FROND_H2F(a_data[k], x);
        FROND_H2F(b_data[k], y);
        if (x < y) return -1;
        if (x > y) return 1;
    }
    if (a_len < b_len) return -1;
    if (a_len > b_len) return 1;
    return 0;

// @binding __mem_index_of_f16
#define FROND_H2F(h, outf) do { \
    uint32_t sgn_ = (uint32_t)((h) >> 15); \
    uint32_t ex_ = (uint32_t)(((h) >> 10) & 0x1F); \
    uint32_t mn_ = (uint32_t)((h) & 0x3FF); \
    uint32_t b_; \
    if (ex_ == 0) { \
        if (mn_ == 0) { b_ = sgn_ << 31; } \
        else { uint32_t e_ = 113; while ((mn_ & 0x400) == 0) { mn_ <<= 1; e_--; } mn_ &= 0x3FF; b_ = (sgn_ << 31) | (e_ << 23) | (mn_ << 13); } \
    } else if (ex_ == 0x1F) { b_ = (sgn_ << 31) | 0x7F800000u | (mn_ << 13); } \
    else { b_ = (sgn_ << 31) | ((ex_ + 112) << 23) | (mn_ << 13); } \
    memcpy(&(outf), &b_, 4); \
} while (0)

    if (needle_len == 0) return 0;
    if (needle_len > hay_len) return -1;
    size_t last = hay_len - needle_len;
    for (size_t i = 0; i <= last; i++) {
        size_t j = 0;
        while (j < needle_len) {
            float x, y;
            FROND_H2F(hay_data[i + j], x);
            FROND_H2F(needle_data[j], y);
            if (x != y) break;
            j++;
        }
        if (j == needle_len) return (int64_t)i;
    }
    return -1;
