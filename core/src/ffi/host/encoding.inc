// @include stdint.h
// @include stddef.h
// @binding __hex_encode
    static const char digits[16] = {
        '0','1','2','3','4','5','6','7','8','9','a','b','c','d','e','f'
    };
    for (size_t i = 0; i < src_len; i++) {
        uint8_t b = src_data[i];
        dst_data[2 * i]     = (uint8_t)digits[b >> 4];
        dst_data[2 * i + 1] = (uint8_t)digits[b & 15];
    }

// @binding __hex_decode
    if (src_len % 2 != 0) return -1;
    const uint8_t* sb = (const uint8_t*)src_data;
    size_t n = src_len / 2;
    for (size_t i = 0; i < n; i++) {
        int hi, lo;
        uint8_t ch = sb[2 * i];
        if (ch >= '0' && ch <= '9') hi = ch - '0';
        else if (ch >= 'a' && ch <= 'f') hi = ch - 'a' + 10;
        else if (ch >= 'A' && ch <= 'F') hi = ch - 'A' + 10;
        else return -1;
        ch = sb[2 * i + 1];
        if (ch >= '0' && ch <= '9') lo = ch - '0';
        else if (ch >= 'a' && ch <= 'f') lo = ch - 'a' + 10;
        else if (ch >= 'A' && ch <= 'F') lo = ch - 'A' + 10;
        else return -1;
        dst_data[i] = (uint8_t)((hi << 4) | lo);
    }
    return (int64_t)n;

// @binding __b64_encode
    static const char alpha[64] = {
        'A','B','C','D','E','F','G','H','I','J','K','L','M','N','O','P',
        'Q','R','S','T','U','V','W','X','Y','Z','a','b','c','d','e','f',
        'g','h','i','j','k','l','m','n','o','p','q','r','s','t','u','v',
        'w','x','y','z','0','1','2','3','4','5','6','7','8','9','+','/'
    };
    size_t i = 0, j = 0;
    for (; i + 3 <= src_len; i += 3, j += 4) {
        uint32_t n = ((uint32_t)src_data[i] << 16)
                   | ((uint32_t)src_data[i + 1] << 8)
                   | (uint32_t)src_data[i + 2];
        dst_data[j]     = (uint8_t)alpha[(n >> 18) & 63];
        dst_data[j + 1] = (uint8_t)alpha[(n >> 12) & 63];
        dst_data[j + 2] = (uint8_t)alpha[(n >> 6) & 63];
        dst_data[j + 3] = (uint8_t)alpha[n & 63];
    }
    size_t rem = src_len - i;
    if (rem == 1) {
        uint32_t n = (uint32_t)src_data[i] << 16;
        dst_data[j]     = (uint8_t)alpha[(n >> 18) & 63];
        dst_data[j + 1] = (uint8_t)alpha[(n >> 12) & 63];
        dst_data[j + 2] = '=';
        dst_data[j + 3] = '=';
    } else if (rem == 2) {
        uint32_t n = ((uint32_t)src_data[i] << 16)
                   | ((uint32_t)src_data[i + 1] << 8);
        dst_data[j]     = (uint8_t)alpha[(n >> 18) & 63];
        dst_data[j + 1] = (uint8_t)alpha[(n >> 12) & 63];
        dst_data[j + 2] = (uint8_t)alpha[(n >> 6) & 63];
        dst_data[j + 3] = '=';
    }

// @binding __b64_decode
    if (src_len % 4 != 0) return -1;
    const uint8_t* sb = (const uint8_t*)src_data;
    size_t pad = 0;
    if (src_len > 0 && sb[src_len - 1] == '=') pad++;
    if (src_len > 1 && sb[src_len - 2] == '=') pad++;
    size_t groups = src_len / 4;
    size_t out_len = groups * 3 - pad;
    size_t k = 0;
    for (size_t g = 0; g < groups; g++) {
        uint32_t v = 0;
        for (size_t q = 0; q < 4; q++) {
            size_t idx = g * 4 + q;
            uint8_t ch = sb[idx];
            if (idx < src_len - pad) {
                int six;
                if (ch >= 'A' && ch <= 'Z') six = ch - 'A';
                else if (ch >= 'a' && ch <= 'z') six = ch - 'a' + 26;
                else if (ch >= '0' && ch <= '9') six = ch - '0' + 52;
                else if (ch == '+') six = 62;
                else if (ch == '/') six = 63;
                else return -1;  // includes '=' before the pad tail
                v = (v << 6) | (uint32_t)six;
            } else {
                v = (v << 6);    // pad positions contribute zero bits
            }
        }
        if (k < out_len) dst_data[k++] = (uint8_t)((v >> 16) & 255);
        if (k < out_len) dst_data[k++] = (uint8_t)((v >> 8) & 255);
        if (k < out_len) dst_data[k++] = (uint8_t)(v & 255);
    }
    return (int64_t)out_len;
