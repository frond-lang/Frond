// @include time.h
// @include windows.h
// @include stdlib.h
// @binding __instant_now_ns
    #if defined(_WIN32) || defined(_WIN64)
        LARGE_INTEGER freq, counter;
        if (!QueryPerformanceFrequency(&freq) || !QueryPerformanceCounter(&counter)) abort();
        const uint64_t ticks = (uint64_t)counter.QuadPart;
        const uint64_t hz = (uint64_t)freq.QuadPart;
        if (hz == 10000000ULL) return (int64_t)(ticks * 100ULL);
        // Only scale the subsecond remainder. Scaling all ticks first
        // overflows after about 31 minutes at 10 MHz.
        return (int64_t)((ticks / hz) * 1000000000ULL
                       + (ticks % hz) * 1000000000ULL / hz);
    #else
        struct timespec ts;
        if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) abort();
        return (int64_t)ts.tv_sec * 1000000000LL + ts.tv_nsec;
    #endif

// @binding __systemtime_now_ns
    #if defined(_WIN32) || defined(_WIN64)
        FILETIME ft;
        GetSystemTimeAsFileTime(&ft);
        ULARGE_INTEGER uli;
        uli.LowPart = ft.dwLowDateTime;
        uli.HighPart = ft.dwHighDateTime;
        return (int64_t)(uli.QuadPart - 116444736000000000ULL) * 100;
    #else
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        return (int64_t)ts.tv_sec * 1000000000LL + ts.tv_nsec;
    #endif

// @binding __sleep_ns
    if (ns <= 0) return;
    #if defined(_WIN32) || defined(_WIN64)
        DWORD ms = (DWORD)((ns + 999999) / 1000000);
        Sleep(ms);
    #else
        struct timespec ts;
        ts.tv_sec = (time_t)(ns / 1000000000LL);
        ts.tv_nsec = (long)(ns % 1000000000LL);
        nanosleep(&ts, NULL);
    #endif

// @binding __localtime_offset_minutes
    #if defined(_WIN32) || defined(_WIN64)
        TIME_ZONE_INFORMATION tzi;
        GetTimeZoneInformation(&tzi);
        return -(int32_t)tzi.Bias;
    #else
        time_t now = time(NULL);
        struct tm tm_local;
        localtime_r(&now, &tm_local);
        return (int32_t)(tm_local.tm_gmtoff / 60);
    #endif
