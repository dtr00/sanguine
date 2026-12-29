// The few calls of POSIX threads that ../soft_threads.inc makes, in Windows' own.
#pragma once
#include <windows.h>
#include <stdint.h>
#include <stdlib.h>

typedef SRWLOCK            pthread_mutex_t;
typedef CONDITION_VARIABLE pthread_cond_t;
typedef HANDLE             pthread_t;
typedef struct { SIZE_T stack; } pthread_attr_t;
#define PTHREAD_MUTEX_INITIALIZER SRWLOCK_INIT
#define PTHREAD_COND_INITIALIZER  CONDITION_VARIABLE_INIT
#define _SC_NPROCESSORS_ONLN 0

static inline void pthread_mutex_lock(pthread_mutex_t *m) { AcquireSRWLockExclusive(m); }
static inline void pthread_mutex_unlock(pthread_mutex_t *m) { ReleaseSRWLockExclusive(m); }
static inline void pthread_cond_wait(pthread_cond_t *c, pthread_mutex_t *m) { (void)SleepConditionVariableSRW(c, m, INFINITE, 0); }
static inline void pthread_cond_signal(pthread_cond_t *c) { WakeConditionVariable(c); }
static inline void pthread_cond_broadcast(pthread_cond_t *c) { WakeAllConditionVariable(c); }
static inline int  pthread_attr_init(pthread_attr_t *a) { a->stack = 0; return 0; }
static inline void pthread_attr_destroy(pthread_attr_t *a) { (void)a; }
static inline void pthread_attr_setstacksize(pthread_attr_t *a, size_t n) { a->stack = n; }
static inline void pthread_detach(pthread_t t) { (void)CloseHandle(t); }
static inline void pthread_setname_np(pthread_t t, const char *name) { (void)t; (void)name; }

typedef struct { void *(*run)(void *); void *arg; } UiThreadStart;
static DWORD WINAPI ui_thread_main(LPVOID p) {
    UiThreadStart s = *(UiThreadStart *)p;
    free(p);
    (void)s.run(s.arg);
    return 0;
}
static inline int pthread_create(pthread_t *t, const pthread_attr_t *a, void *(*run)(void *), void *arg) {
    UiThreadStart *s = malloc(sizeof(*s));
    if (!s) return 1;
    *s = (UiThreadStart){ run, arg };
    *t = CreateThread(NULL, a->stack, ui_thread_main, s, STACK_SIZE_PARAM_IS_A_RESERVATION, NULL);
    if (*t) return 0;
    free(s);
    return 1;
}
static inline long sysconf(int what) {
    (void)what;
    SYSTEM_INFO si;
    GetSystemInfo(&si);
    return (long)si.dwNumberOfProcessors;
}
