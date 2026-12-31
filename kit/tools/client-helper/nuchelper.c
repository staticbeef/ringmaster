// Helper that runs inside the game on a phone without root (specs/client_patch.md).
//
// tools/patch_apk.py puts this file in the APK as lib/arm64-v8a/libmain.so and keeps Unity's own
// loader beside it as libmain_orig.so. Android loads us when the game asks for "main"; we set
// things up and hand over to the real loader. What we do, all inside this one process:
//
// 1. Connections, through a kernel filter (seccomp) on every thread: each connect, sendmsg,
//    sendmmsg and addressed sendto comes to us first. Port 80 or 443 of any address goes to the PC
//    instead (its plain and TLS ports); the PC and loopback pass; everything else is refused.
//    Same for datagrams, which are never redirected. No code is changed, which matters: AppGuard
//    ends the game with "security policy violation [Code:00000006]" on a real arm64 phone when
//    libc's code is rewritten (seen on a Pixel 8 Pro, 2026-12-31). Host names resolve normally.
// 2. Fallback, only if the kernel filter cannot be put in place or is not seen working (e.g. an
//    x86 emulator running arm64 code): libc's connection functions are rewritten as before, and
//    every host name lookup answers 127.0.0.1, so nothing is looked up outside.
// 3. Game data in memory, once the game has decrypted it:
//    - the first of its built-in server keys is replaced by our server's key (as tools/swap_pin.py),
//    - its first address loses the "s" of https, because a phone cannot be made to trust our CA.
//
// Settings (PC address, ports, key) are written into g_cfg by the patcher. With no settings the
// helper still refuses every outside connection.
//
// Limits: anything outside this process is not covered. With the kernel filter, direct system
// calls are covered too; in the fallback only code that goes through libc is.
#include <jni.h>
#include <android/log.h>
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <unistd.h>

#define LOG(...) __android_log_print(ANDROID_LOG_INFO, "nuchelper", __VA_ARGS__)

// ---- settings -------------------------------------------------------------------------------
#define CFG_MARK "NUCCFG1:"
#define CFG_SIZE 1024
__attribute__((used)) static volatile char g_cfg[8 + CFG_SIZE] = CFG_MARK;

static uint32_t g_host;            // PC address, network byte order; 0 = not set
static uint16_t g_http = 8080, g_https = 8443;
static char g_pin[541];

static void read_settings(void) {
    char buf[CFG_SIZE + 1];
    for (int i = 0; i < CFG_SIZE; i++) buf[i] = g_cfg[8 + i];
    buf[CFG_SIZE] = 0;
    char *save = NULL;
    for (char *line = strtok_r(buf, "\n", &save); line; line = strtok_r(NULL, "\n", &save)) {
        char *eq = strchr(line, '=');
        if (!eq) continue;
        *eq++ = 0;
        if (!strcmp(line, "host")) { struct in_addr a; if (inet_pton(AF_INET, eq, &a) == 1) g_host = a.s_addr; }
        else if (!strcmp(line, "http_port")) g_http = (uint16_t)atoi(eq);
        else if (!strcmp(line, "https_port")) g_https = (uint16_t)atoi(eq);
        else if (!strcmp(line, "pin") && strlen(eq) == 540) strcpy(g_pin, eq);
    }
}

// ---- connections ----------------------------------------------------------------------------
static int g_kernel;  // 1 = the kernel filter is in place: names resolve normally, see filter()
static int is_loopback(uint32_t ip_be) { return (ntohl(ip_be) >> 24) == 127; }

// Decide what happens to an address. Returns 0 to let it through (maybe rewritten in out), -1 to refuse.
// stream: rewrite loopback ports 80/443 to the PC.
static int filter(const struct sockaddr *sa, socklen_t len, struct sockaddr_storage *out, int stream) {
    if (!sa || len < sizeof(sa_family_t)) return 0;
    if (sa->sa_family == AF_INET && len >= sizeof(struct sockaddr_in)) {
        struct sockaddr_in *in = (struct sockaddr_in *)out;
        memcpy(in, sa, sizeof(*in));
        if (is_loopback(in->sin_addr.s_addr)) {
            uint16_t p = ntohs(in->sin_port);
            if (stream && g_host && (p == 80 || p == 443)) {
                in->sin_addr.s_addr = g_host;
                in->sin_port = htons(p == 80 ? g_http : g_https);
            }
            return 0;
        }
        if (g_host && in->sin_addr.s_addr == g_host) return 0;
        if (g_kernel && stream && g_host) {  // a real address of some host: its web ports go to the PC
            uint16_t p = ntohs(in->sin_port);
            if (p == 80 || p == 443) {
                in->sin_addr.s_addr = g_host;
                in->sin_port = htons(p == 80 ? g_http : g_https);
                return 0;
            }
        }
        return -1;
    }
    if (sa->sa_family == AF_INET6 && len >= sizeof(struct sockaddr_in6)) {
        struct sockaddr_in6 *in6 = (struct sockaddr_in6 *)out;
        memcpy(in6, sa, sizeof(*in6));
        uint8_t *a = in6->sin6_addr.s6_addr;
        static const uint8_t mapped[12] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff};
        int v4 = !memcmp(a, mapped, 12);
        uint32_t ip;
        memcpy(&ip, a + 12, 4);
        int lo = IN6_IS_ADDR_LOOPBACK(&in6->sin6_addr) || (v4 && is_loopback(ip));
        if (lo) {
            uint16_t p = ntohs(in6->sin6_port);
            if (stream && g_host && (p == 80 || p == 443)) {
                memcpy(a, mapped, 12);
                memcpy(a + 12, &g_host, 4);
                in6->sin6_port = htons(p == 80 ? g_http : g_https);
            }
            return 0;
        }
        if (v4 && g_host && ip == g_host) return 0;
        if (g_kernel && stream && g_host) {
            uint16_t p = ntohs(in6->sin6_port);
            if (p == 80 || p == 443) {
                memcpy(a, mapped, 12);
                memcpy(a + 12, &g_host, 4);
                in6->sin6_port = htons(p == 80 ? g_http : g_https);
                return 0;
            }
        }
        return -1;
    }
    return 0;  // unix sockets, netlink, AF_UNSPEC (a datagram socket being disconnected)
}

static int my_connect(int fd, const struct sockaddr *sa, socklen_t len) {
    struct sockaddr_storage st;
    if (filter(sa, len, &st, 1) < 0) { errno = ECONNREFUSED; return -1; }
    int inet = sa && (sa->sa_family == AF_INET || sa->sa_family == AF_INET6);
    return (int)syscall(__NR_connect, fd, inet ? (const struct sockaddr *)&st : sa, len);
}

static ssize_t my_sendto(int fd, const void *buf, size_t n, int flags, const struct sockaddr *sa, socklen_t len) {
    struct sockaddr_storage st;
    if (sa && filter(sa, len, &st, 0) < 0) { errno = ENETUNREACH; return -1; }
    return syscall(__NR_sendto, fd, buf, n, flags, sa, len);
}

static ssize_t my_sendmsg(int fd, const struct msghdr *m, int flags) {
    struct sockaddr_storage st;
    if (m && m->msg_name && filter(m->msg_name, m->msg_namelen, &st, 0) < 0) { errno = ENETUNREACH; return -1; }
    return syscall(__NR_sendmsg, fd, m, flags);
}

static int my_sendmmsg(int fd, struct mmsghdr *v, unsigned int n, int flags) {
    struct sockaddr_storage st;
    for (unsigned int i = 0; v && i < n; i++)
        if (v[i].msg_hdr.msg_name && filter(v[i].msg_hdr.msg_name, v[i].msg_hdr.msg_namelen, &st, 0) < 0) {
            errno = ENETUNREACH;
            return -1;
        }
    return (int)syscall(__NR_sendmmsg, fd, v, n, flags);
}

// ---- names ----------------------------------------------------------------------------------
// One result, laid out as bionic's own (struct and address in one block), so its freeaddrinfo works.
static int answer(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res) {
    int family = hints ? hints->ai_family : AF_UNSPEC;
    int socktype = hints && hints->ai_socktype ? hints->ai_socktype : SOCK_STREAM;
    int proto = hints ? hints->ai_protocol : 0;
    uint16_t port = service ? htons((uint16_t)atoi(service)) : 0;
    struct in_addr v4 = {htonl(INADDR_LOOPBACK)};
    struct in6_addr v6;
    int have6 = 0;
    if (!res) return EAI_FAIL;
    if (node) {
        if (inet_pton(AF_INET, node, &v4) == 1) { /* a number: keep it; the connection filter decides */ }
        else if (inet_pton(AF_INET6, node, &v6) == 1) have6 = 1;
        else v4.s_addr = htonl(INADDR_LOOPBACK);  // every name is this device, see filter()
    } else if (hints && (hints->ai_flags & AI_PASSIVE)) {
        v4.s_addr = htonl(INADDR_ANY);
    }
    if (!have6 && family == AF_INET6) {  // asked for IPv6 only: the same address, v4-mapped
        memset(&v6, 0, sizeof(v6));
        v6.s6_addr[10] = v6.s6_addr[11] = 0xff;
        memcpy(v6.s6_addr + 12, &v4, 4);
        have6 = 1;
    }
    if (have6 && family == AF_INET) return EAI_NONAME;
    socklen_t alen = have6 ? sizeof(struct sockaddr_in6) : sizeof(struct sockaddr_in);
    struct addrinfo *ai = calloc(1, sizeof(*ai) + alen);
    if (!ai) return EAI_MEMORY;
    ai->ai_family = have6 ? AF_INET6 : AF_INET;
    ai->ai_socktype = socktype;
    ai->ai_protocol = proto;
    ai->ai_addrlen = alen;
    ai->ai_addr = (struct sockaddr *)(ai + 1);
    if (have6) {
        struct sockaddr_in6 *s = (struct sockaddr_in6 *)ai->ai_addr;
        s->sin6_family = AF_INET6; s->sin6_port = port; s->sin6_addr = v6;
    } else {
        struct sockaddr_in *s = (struct sockaddr_in *)ai->ai_addr;
        s->sin_family = AF_INET; s->sin_port = port; s->sin_addr = v4;
    }
    *res = ai;
    return 0;
}

static int my_getaddrinfo(const char *n, const char *s, const struct addrinfo *h, struct addrinfo **r) {
    return answer(n, s, h, r);
}
static int my_gai_fornet(const char *n, const char *s, const struct addrinfo *h, unsigned netid, unsigned mark,
                         struct addrinfo **r) {
    (void)netid; (void)mark;
    return answer(n, s, h, r);
}
static int my_gai_forcontext(const char *n, const char *s, const struct addrinfo *h, const void *ctx,
                             struct addrinfo **r) {
    (void)ctx;
    return answer(n, s, h, r);
}

// ---- putting our functions in place of libc's --------------------------------------------------
// The first instruction of the libc function becomes a branch to a small jump pad we map close by
// (a branch reaches 128 MB); the pad jumps to our function. Our functions never call the old ones.
#ifndef MAP_FIXED_NOREPLACE
#define MAP_FIXED_NOREPLACE 0x100000
#endif
static uint32_t *g_pad;
static int g_pad_used, g_pad_slots;

static uint32_t *map_near(uintptr_t target, size_t page) {
    FILE *f = fopen("/proc/self/maps", "r");
    if (!f) return NULL;
    char line[512];
    uintptr_t prev_end = 0, best = 0, best_dist = (uintptr_t)-1;
    while (fgets(line, sizeof(line), f)) {
        unsigned long long s, e;
        if (sscanf(line, "%llx-%llx", &s, &e) != 2) continue;
        if (prev_end && s > prev_end && s - prev_end >= 2 * page) {
            // nearest free page of this gap to the target
            uintptr_t lo = prev_end, hi = (uintptr_t)s - page;
            uintptr_t at = target < lo ? lo : (target > hi ? hi : (target & ~(page - 1)));
            uintptr_t d = at > target ? at - target : target - at;
            if (d < best_dist) { best_dist = d; best = at; }
        }
        prev_end = (uintptr_t)e;
    }
    fclose(f);
    if (!best || best_dist > (120u << 20)) return NULL;
    void *p = mmap((void *)best, page, PROT_READ | PROT_WRITE | PROT_EXEC,
                   MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
    if (p == MAP_FAILED) return NULL;
    if ((uintptr_t)p != best) { munmap(p, page); return NULL; }  // old kernel ignored the flag
    return p;
}

static int hook(const char *name, void *ours) {
    void *sym = dlsym(RTLD_DEFAULT, name);
    if (!sym) { LOG("hook %s: not in this libc", name); return 0; }
    size_t page = (size_t)sysconf(_SC_PAGESIZE);
    uintptr_t t = (uintptr_t)sym;
    if (!g_pad) {
        g_pad = map_near(t, page);
        if (!g_pad) { LOG("hook %s: no room for a jump pad near libc", name); return -1; }
        g_pad_slots = (int)(page / 16);
    }
    if (g_pad_used >= g_pad_slots) return -1;
    uint32_t *slot = g_pad + 4 * g_pad_used;
    intptr_t off = (intptr_t)slot - (intptr_t)t;
    if (off >= (127 << 20) || off <= -(127 << 20)) { LOG("hook %s: pad out of reach", name); return -1; }
    slot[0] = 0x58000051;  // ldr x17, #8
    slot[1] = 0xd61f0220;  // br x17
    memcpy(slot + 2, &ours, 8);
    __builtin___clear_cache((char *)slot, (char *)(slot + 4));
    g_pad_used++;
    uintptr_t pg = t & ~(page - 1);
    if (mprotect((void *)pg, page, PROT_READ | PROT_WRITE | PROT_EXEC)) {
        LOG("hook %s: cannot write libc code (errno %d)", name, errno);
        return -1;
    }
    *(uint32_t *)t = 0x14000000u | (((uint32_t)(off >> 2)) & 0x03ffffffu);  // b pad
    __builtin___clear_cache((char *)t, (char *)t + 4);
    mprotect((void *)pg, page, PROT_READ | PROT_EXEC);
    LOG("hook %s ok", name);
    return 1;
}

// ---- game data in memory ---------------------------------------------------------------------
static const uint8_t META_MAGIC[8] = {0xaf, 0x1b, 0xb1, 0xfa, 0x1f, 0, 0, 0};  // magic + version 31
#define LIT_KEY 1570     // first built-in server key, 540 hex characters
#define LIT_URL 18764    // first address the game contacts
static const char URL_OLD[] = "https://cdn-aussetzen-bb.pinkcore.net";
static const char URL_NEW[] = "http://cdn-aussetzen-bb.pinkcore.net";

static uint32_t u32(const uint8_t *p) { uint32_t v; memcpy(&v, p, 4); return v; }

// 1 = both done, 0 = this is the table but its data is not ready, -1 = not a usable table
static int patch_table(uint8_t *m, size_t size, int *key_done, int *url_done) {
    uint32_t lit_off = u32(m + 8), data_off = u32(m + 16);
    if (lit_off >= size || data_off >= size || (size_t)lit_off + (LIT_URL + 1) * 8 > size) return -1;
    uint8_t *ek = m + lit_off + LIT_KEY * 8, *eu = m + lit_off + LIT_URL * 8;
    if (!*key_done && u32(ek) == 540 && (size_t)data_off + u32(ek + 4) + 540 <= size) {
        uint8_t *d = m + data_off + u32(ek + 4);
        if (!memcmp(d, "3082010A0282010100", 18)) {
            if (g_pin[0]) { memcpy(d, g_pin, 540); LOG("server key replaced"); }
            else LOG("no key in the settings: server key left as it is");
            *key_done = 1;
        }
    }
    if (!*url_done && (size_t)data_off + u32(eu + 4) + sizeof(URL_OLD) <= size) {
        uint8_t *d = m + data_off + u32(eu + 4);
        if (u32(eu) == sizeof(URL_OLD) - 1 && !memcmp(d, URL_OLD, sizeof(URL_OLD) - 1)) {
            memcpy(d, URL_NEW, sizeof(URL_NEW) - 1);
            uint32_t n = sizeof(URL_NEW) - 1;
            memcpy(eu, &n, 4);
            LOG("first address set to plain http");
            *url_done = 1;
        }
    }
    return *key_done && *url_done;
}

static void *patch_thread(void *arg) {
    (void)arg;
    int key_done = 0, url_done = 0;
    for (int tries = 0; tries < 60000; tries++) {  // up to 5 minutes
        FILE *f = fopen("/proc/self/maps", "r");
        if (f) {
            char line[512];
            while (fgets(line, sizeof(line), f)) {
                unsigned long long s, e;
                char perms[8] = {0};
                if (sscanf(line, "%llx-%llx %7s", &s, &e, perms) != 3) continue;
                if (perms[0] != 'r' || perms[1] != 'w' || e - s < 0x800000) continue;
                if (strstr(line, ".so") || strstr(line, "/dev/") || strstr(line, "dalvik")) continue;
                // The table is at the start of its mapping, or just behind an allocator header.
                size_t scan = 0x10000;
                for (size_t o = 0; o < scan; o += 8) {
                    uint8_t *m = (uint8_t *)(uintptr_t)s + o;
                    if (memcmp(m, META_MAGIC, 8)) continue;
                    if (patch_table(m, (size_t)(e - s) - o, &key_done, &url_done) == 1) {
                        fclose(f);
                        LOG("game data patched after %d ms", tries * 5);
                        return NULL;
                    }
                    break;
                }
            }
            fclose(f);
        }
        usleep(5000);
    }
    LOG("game data NOT patched (key %d, address %d): wrong game version?", key_done, url_done);
    return NULL;
}

// ---- kernel filter (seccomp) -------------------------------------------------------------------
// Instead of rewriting libc (which AppGuard detects on a real arm64 phone: code 00000006), the
// kernel stops every connect, sendmsg, sendmmsg and every sendto that carries an address, unless
// it comes from our own system-call stub. The stopped call arrives here as SIGSYS; we apply
// filter() and make the call ourselves through the stub, or refuse it. No code is changed, and
// direct system calls are covered too. The filter holds for every thread and cannot be removed.
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <signal.h>
#include <stddef.h>
#include <sys/prctl.h>
#include <ucontext.h>

#ifndef SYS_SECCOMP
#define SYS_SECCOMP 1
#endif

long nuc_sys(long nr, long a, long b, long c, long d, long e, long f);
extern char nuc_sys_svc[];
__asm__(".text\n.p2align 2\n"
        ".globl nuc_sys\n.hidden nuc_sys\n.type nuc_sys,%function\nnuc_sys:\n"
        "  mov x8, x0\n  mov x0, x1\n  mov x1, x2\n  mov x2, x3\n  mov x3, x4\n  mov x4, x5\n  mov x5, x6\n"
        ".globl nuc_sys_svc\n.hidden nuc_sys_svc\nnuc_sys_svc:\n"
        "  svc #0\n  ret\n"
        ".size nuc_sys, .-nuc_sys\n");

static volatile int g_trapped;

static long checked_msg(const struct msghdr *m) {
    struct sockaddr_storage st;
    return (m && m->msg_name && filter(m->msg_name, m->msg_namelen, &st, 0) < 0) ? -ENETUNREACH : 0;
}

static void on_sigsys(int sig, siginfo_t *si, void *ucv) {
    (void)sig;
    if (!si || si->si_code != SYS_SECCOMP) return;
    ucontext_t *uc = (ucontext_t *)ucv;
    unsigned long long *r = (unsigned long long *)uc->uc_mcontext.regs;
    int saved = errno;
    long ret;
    struct sockaddr_storage st;
    g_trapped = 1;
    switch ((long)r[8]) {
    case __NR_connect: {
        const struct sockaddr *sa = (const struct sockaddr *)(uintptr_t)r[1];
        socklen_t len = (socklen_t)r[2];
        if (filter(sa, len, &st, 1) < 0) { ret = -ECONNREFUSED; break; }
        int inet = sa && len >= sizeof(sa_family_t) && (sa->sa_family == AF_INET || sa->sa_family == AF_INET6);
        ret = nuc_sys(__NR_connect, (long)r[0], inet ? (long)&st : (long)sa, (long)len, 0, 0, 0);
        break;
    }
    case __NR_sendto: {
        const struct sockaddr *sa = (const struct sockaddr *)(uintptr_t)r[4];
        if (sa && filter(sa, (socklen_t)r[5], &st, 0) < 0) { ret = -ENETUNREACH; break; }
        ret = nuc_sys(__NR_sendto, (long)r[0], (long)r[1], (long)r[2], (long)r[3], (long)r[4], (long)r[5]);
        break;
    }
    case __NR_sendmsg:
        ret = checked_msg((const struct msghdr *)(uintptr_t)r[1]);
        if (!ret) ret = nuc_sys(__NR_sendmsg, (long)r[0], (long)r[1], (long)r[2], 0, 0, 0);
        break;
    case __NR_sendmmsg: {
        struct mmsghdr *v = (struct mmsghdr *)(uintptr_t)r[1];
        unsigned int n = (unsigned int)r[2];
        ret = 0;
        for (unsigned int i = 0; v && i < n && !ret; i++) ret = checked_msg(&v[i].msg_hdr);
        if (!ret) ret = nuc_sys(__NR_sendmmsg, (long)r[0], (long)r[1], (long)r[2], (long)r[3], 0, 0);
        break;
    }
    default:
        ret = -ENOSYS;
    }
    r[0] = (unsigned long long)ret;
    errno = saved;
}

// 0 = in place and seen working; below 0 = not in place (the caller falls back).
static int kernel_filter(void) {
    uint64_t ip = (uint64_t)(uintptr_t)nuc_sys_svc;
    uint32_t lo = (uint32_t)ip, hi = (uint32_t)(ip >> 32);
    if ((uint32_t)((ip + 4) >> 32) != hi) return -1;  // stub straddles a 4 GB line: not handled
    struct sock_filter f[] = {
        /*  0 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
        /*  1 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_AARCH64, 1, 0),
        /*  2 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        /*  3 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        /*  4 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_connect, 8, 0),
        /*  5 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_sendmsg, 7, 0),
        /*  6 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_sendmmsg, 6, 0),
        /*  7 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_sendto, 1, 0),
        /*  8 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        // sendto without an address goes to the peer connect() already checked
        /*  9 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args) + 4 * 8),
        /* 10 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 0, 0, 2),
        /* 11 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args) + 4 * 8 + 4),
        /* 12 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 0, 6, 0),
        // our own stub may call; the kernel reports the svc address or the one after it
        /* 13 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, instruction_pointer)),
        /* 14 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, lo, 1, 0),
        /* 15 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, lo + 4, 0, 2),
        /* 16 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, instruction_pointer) + 4),
        /* 17 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, hi, 1, 0),
        /* 18 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRAP),
        /* 19 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog prog = {(unsigned short)(sizeof(f) / sizeof(f[0])), f};

    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_sigaction = on_sigsys;
    sa.sa_flags = SA_SIGINFO;
    sigemptyset(&sa.sa_mask);
    if (sigaction(SIGSYS, &sa, NULL)) { LOG("filter: no SIGSYS handler (errno %d)", errno); return -2; }
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)) { LOG("filter: no_new_privs refused (errno %d)", errno); return -3; }
    long r = syscall(__NR_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_TSYNC, &prog);
    if (r != 0) { LOG("filter: not installed (result %ld, errno %d)", r, errno); return -4; }

    // Prove it: a datagram "connection" to a documentation address must come back refused by us.
    g_trapped = 0;
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in t;
    memset(&t, 0, sizeof(t));
    t.sin_family = AF_INET;
    t.sin_port = htons(9);
    inet_pton(AF_INET, "192.0.2.1", &t.sin_addr);
    int c = connect(s, (struct sockaddr *)&t, sizeof(t));
    int e = errno;
    if (s >= 0) close(s);
    if (!g_trapped || c == 0) {
        LOG("filter: installed but not seen working (trapped %d, connect %d, errno %d)", g_trapped, c, e);
        return -5;
    }
    LOG("kernel filter in place (test connection refused, errno %d)", e);
    return 0;
}

// ---- entry ----------------------------------------------------------------------------------
JNIEXPORT jint JNI_OnLoad(JavaVM *vm, void *reserved) {
    read_settings();
    char host[32] = "(not set)";
    if (g_host) inet_ntop(AF_INET, &g_host, host, sizeof(host));
    LOG("helper start: PC %s, http %u, https %u, key %s", host, g_http, g_https, g_pin[0] ? "set" : "not set");

    int bad = 0;
    g_kernel = 1;
    if (kernel_filter() != 0) {
        g_kernel = 0;
        LOG("falling back to rewriting libc");
        bad |= hook("connect", my_connect) < 0;
        bad |= hook("sendto", my_sendto) < 0;
        bad |= hook("sendmsg", my_sendmsg) < 0;
        bad |= hook("sendmmsg", my_sendmmsg) < 0;
        bad |= hook("getaddrinfo", my_getaddrinfo) < 0;
        hook("android_getaddrinfofornet", my_gai_fornet);
        hook("android_getaddrinfofornetcontext", my_gai_forcontext);
    }
    if (bad) {
        // Without the connection filter the game could reach the real servers: do not start it.
        LOG("connection filter NOT in place: stopping the game");
        _exit(1);
    }

    pthread_t th;
    pthread_attr_t at;
    pthread_attr_init(&at);
    pthread_attr_setdetachstate(&at, PTHREAD_CREATE_DETACHED);
    pthread_create(&th, &at, patch_thread, NULL);

    Dl_info di;
    char path[512] = {0};
    if (!dladdr((void *)&JNI_OnLoad, &di) || !di.dli_fname) return JNI_ERR;
    strncpy(path, di.dli_fname, sizeof(path) - 32);
    char *slash = strrchr(path, '/');
    if (!slash) return JNI_ERR;
    strcpy(slash + 1, "libmain_orig.so");
    void *h = dlopen(path, RTLD_NOW | RTLD_GLOBAL);
    if (!h) { LOG("cannot load %s: %s", path, dlerror()); return JNI_ERR; }
    jint (*real)(JavaVM *, void *) = dlsym(h, "JNI_OnLoad");
    return real ? real(vm, reserved) : JNI_VERSION_1_6;
}
