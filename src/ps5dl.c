/* ps5dl - a download queue that runs on a jailbroken PS5.
 *
 * Sent as a payload to the ELF loader (port 9021). It works through
 * /data/ps5dl/queue/NNNN.job files in number order, one game at a time:
 *
 *     url=https://...            (the direct link, any characters)
 *     out=/data/homebrew/game.7z (where to save it)
 *     connections=8              (optional, 1-16)
 *     insecure=0                 (optional, 1 = skip certificate checks)
 *     cafile=/path/extra-ca.pem  (optional, extra trusted certificate)
 *
 * Finished jobs are renamed .done / .failed / .skipped. A job whose link
 * expires while other games are waiting is renamed .expired (progress kept)
 * and the next game starts; writing a fresh link back to NNNN.job brings it
 * back. New .job files can be added at any time. It stays loaded with an
 * empty queue, waiting for more.
 *
 * A web page on port 8095 (http://<ps5-ip>:8095) shows progress and adds,
 * relinks and removes downloads from a phone or any browser on the network.
 *
 * Own HTTPS (mbedTLS, Mozilla CA bundle) over plain sockets, DNS fallback
 * (1.1.1.1 / 8.8.8.8), redirects, parallel ranged downloads that each stay
 * on one long connection, resume after a crash or stop, notifications, and
 * /data/ps5dl/status.txt (rewritten every second, with a heartbeat).
 *
 * Control files in /data/ps5dl: "stop" pauses everything (progress kept)
 * until it's deleted, "skip" moves past the current game.
 *
 * Build for PS5:  make            Build for testing on Linux:  make native
 */

#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#include <mbedtls/ctr_drbg.h>
#include <mbedtls/entropy.h>
#include <mbedtls/error.h>
#include <mbedtls/ssl.h>
#include <mbedtls/x509_crt.h>
#include <psa/crypto.h>

#include "cacert.h"
#include "webui.h" /* generated from webui.html by tools/gen_webui.py */

/* All string copies below are bounded on purpose; gcc warns about possible
 * truncation of very long links, which is safe here. */
#if defined(__GNUC__) && !defined(__clang__)
#pragma GCC diagnostic ignored "-Wformat-truncation"
#endif

#ifndef MBEDTLS_ERR_NET_SEND_FAILED
#define MBEDTLS_ERR_NET_SEND_FAILED -0x004E
#endif
#ifndef MBEDTLS_ERR_NET_RECV_FAILED
#define MBEDTLS_ERR_NET_RECV_FAILED -0x004C
#endif

#define VERSION "2.1"
#define WEB_PORT 8095
#define CHUNK ((long long)8 * 1024 * 1024) /* resume granularity */
#define MAX_CONN 16
#define URL_MAX 8192
#define BUF_SIZE (256 * 1024)
#define STATE_MAGIC "PS5DL01\n"
#define STATE_HDR 24

enum { OK = 0, E_NET = -1, E_EXPIRED = -2, E_FATAL = -3, E_STOP = -4 };

/* ------------------------------------------------------------ globals -- */

static char g_base[512] = "/data/ps5dl";
static char p_job[700], p_status[600], p_log[600], p_stop[600], p_lock[600];
static char p_queue[600], p_skip[600];

static struct {
  pthread_mutex_t mu;
  pthread_cond_t cv;
  char url[URL_MAX];
  int url_gen;
  int expired;          /* waiting for a fresh link */
  int refresher;        /* a thread is polling job.txt */
  int stop;
  int fatal;
  char msg[512];
  long long total;
  long long done;       /* bytes written (for progress) */
  int out_fd;
  int state_fd;
  unsigned char *chunk_done;
  long long nchunks;
  int ranged;
  int insecure;
  int active_workers;
  int reason;           /* why this job stopped early (R_*) */
} G = {PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER, .state_fd = -1, .out_fd = -1};

static mbedtls_x509_crt g_ca;
static char g_out[1024];
static int g_conns = 8;
static char g_cafile[1024];

/* ------------------------------------------------- notify / logging -- */

#ifndef NATIVE
typedef struct notify_request {
  char useless1[45];
  char message[3075];
} notify_request_t;
int sceKernelSendNotificationRequest(int, notify_request_t *, size_t, int);
#endif

static void notify(const char *fmt, ...) {
  char msg[1024];
  va_list ap;
  va_start(ap, fmt);
  vsnprintf(msg, sizeof msg, fmt, ap);
  va_end(ap);
#ifdef NATIVE
  printf("[NOTIFY] %s\n", msg);
  fflush(stdout);
#else
  notify_request_t req;
  memset(&req, 0, sizeof req);
  snprintf(req.message, sizeof req.message, "%s", msg);
  sceKernelSendNotificationRequest(0, &req, sizeof req, 0);
#endif
}

static pthread_mutex_t log_mu = PTHREAD_MUTEX_INITIALIZER;
static void logmsg(const char *fmt, ...) {
  char msg[1200];
  va_list ap;
  va_start(ap, fmt);
  vsnprintf(msg, sizeof msg, fmt, ap);
  va_end(ap);
  time_t t = time(NULL);
  struct tm tm;
  localtime_r(&t, &tm);
  char ts[32];
  strftime(ts, sizeof ts, "%H:%M:%S", &tm);
  pthread_mutex_lock(&log_mu);
  FILE *f = fopen(p_log, "a");
  if (f) {
    fprintf(f, "%s %s\n", ts, msg);
    fclose(f);
  }
  printf("%s %s\n", ts, msg);
  fflush(stdout);
  pthread_mutex_unlock(&log_mu);
}

static double now_s(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return ts.tv_sec + ts.tv_nsec / 1e9;
}

static void sleep_s(double s) {
  struct timespec ts;
  ts.tv_sec = (time_t)s;
  ts.tv_nsec = (long)((s - (double)ts.tv_sec) * 1e9);
  nanosleep(&ts, NULL);
}

static int file_exists(const char *p) {
  struct stat st;
  return stat(p, &st) == 0;
}

static void mkdirs(const char *path) {
  char tmp[1024];
  snprintf(tmp, sizeof tmp, "%s", path);
  for (char *p = tmp + 1; *p; p++) {
    if (*p == '/') {
      *p = 0;
      mkdir(tmp, 0777);
      *p = '/';
    }
  }
  mkdir(tmp, 0777);
}

/* ---------------------------------------------------------- job file -- */

static void trim(char *s) {
  size_t n = strlen(s);
  while (n && (s[n - 1] == '\n' || s[n - 1] == '\r' || s[n - 1] == ' ' || s[n - 1] == '\t'))
    s[--n] = 0;
}

/* Reads job.txt. url may be NULL to only refresh other fields. */
static int read_job(char *url, size_t urlsz) {
  FILE *f = fopen(p_job, "r");
  if (!f) return -1;
  char *line = malloc(URL_MAX + 64);
  int have_url = 0;
  while (fgets(line, URL_MAX + 64, f)) {
    trim(line);
    char *eq = strchr(line, '=');
    if (!eq) continue;
    *eq = 0;
    const char *k = line, *v = eq + 1;
    if (!strcmp(k, "url") && url) {
      snprintf(url, urlsz, "%s", v);
      have_url = 1;
    } else if (!strcmp(k, "out")) {
      snprintf(g_out, sizeof g_out, "%s", v);
    } else if (!strcmp(k, "connections")) {
      g_conns = atoi(v);
    } else if (!strcmp(k, "insecure")) {
      G.insecure = atoi(v);
    } else if (!strcmp(k, "cafile")) {
      snprintf(g_cafile, sizeof g_cafile, "%s", v);
    }
  }
  free(line);
  fclose(f);
  if (g_conns < 1) g_conns = 1;
  if (g_conns > MAX_CONN) g_conns = MAX_CONN;
  return (url && !have_url) ? -1 : 0;
}

/* --------------------------------------------------------------- URL -- */

typedef struct {
  int tls;
  char host[256];
  int port;
  char path[URL_MAX];
} url_t;

static int url_parse(const char *s, url_t *u) {
  memset(u, 0, sizeof *u);
  const char *p;
  if (!strncasecmp(s, "https://", 8)) {
    u->tls = 1;
    u->port = 443;
    p = s + 8;
  } else if (!strncasecmp(s, "http://", 7)) {
    u->port = 80;
    p = s + 7;
  } else
    return -1;
  const char *slash = strpbrk(p, "/?#");
  size_t hl = slash ? (size_t)(slash - p) : strlen(p);
  char hostport[300];
  if (hl == 0 || hl >= sizeof hostport) return -1;
  memcpy(hostport, p, hl);
  hostport[hl] = 0;
  char *at = strrchr(hostport, '@'); /* drop user:pass@ */
  char *hp = at ? at + 1 : hostport;
  char *colon = strrchr(hp, ':');
  if (colon && !strchr(hp, ']')) {
    *colon = 0;
    u->port = atoi(colon + 1);
  }
  if (strlen(hp) >= sizeof u->host) return -1;
  snprintf(u->host, sizeof u->host, "%s", hp);
  if (!slash)
    snprintf(u->path, sizeof u->path, "/");
  else if (*slash == '/')
    snprintf(u->path, sizeof u->path, "%s", slash);
  else
    snprintf(u->path, sizeof u->path, "/%s", slash);
  char *hash = strchr(u->path, '#');
  if (hash) *hash = 0;
  return 0;
}

/* Resolve a Location header against the current URL. */
static void url_join(const char *base, const char *loc, char *out, size_t outsz) {
  if (!strncasecmp(loc, "http://", 7) || !strncasecmp(loc, "https://", 8)) {
    snprintf(out, outsz, "%s", loc);
    return;
  }
  url_t b;
  url_parse(base, &b);
  const char *scheme = b.tls ? "https" : "http";
  int defport = b.tls ? 443 : 80;
  char hostport[300];
  if (b.port == defport)
    snprintf(hostport, sizeof hostport, "%s", b.host);
  else
    snprintf(hostport, sizeof hostport, "%s:%d", b.host, b.port);
  if (!strncmp(loc, "//", 2)) {
    snprintf(out, outsz, "%s:%s", scheme, loc);
  } else if (loc[0] == '/') {
    snprintf(out, outsz, "%s://%s%s", scheme, hostport, loc);
  } else {
    char dir[URL_MAX];
    snprintf(dir, sizeof dir, "%s", b.path);
    char *q = strchr(dir, '?');
    if (q) *q = 0;
    char *slash = strrchr(dir, '/');
    if (slash) slash[1] = 0;
    snprintf(out, outsz, "%s://%s%s%s", scheme, hostport, dir, loc);
  }
}

/* --------------------------------------------------------------- DNS -- */

static int dns_udp_query(const char *host, const char *server, struct in_addr *out) {
  unsigned char q[512], r[1500];
  size_t n = 0;
  uint16_t id;
  arc4random_buf(&id, sizeof id);
  q[n++] = id >> 8;
  q[n++] = id & 0xff;
  q[n++] = 0x01; q[n++] = 0x00; /* recursion desired */
  q[n++] = 0; q[n++] = 1;       /* 1 question */
  memset(q + n, 0, 6);
  n += 6;
  const char *p = host;
  while (*p) {
    const char *dot = strchr(p, '.');
    size_t l = dot ? (size_t)(dot - p) : strlen(p);
    if (l == 0 || l > 63 || n + l + 6 > sizeof q) return -1;
    q[n++] = (unsigned char)l;
    memcpy(q + n, p, l);
    n += l;
    p += l;
    if (*p == '.') p++;
  }
  q[n++] = 0;
  q[n++] = 0; q[n++] = 1; /* type A */
  q[n++] = 0; q[n++] = 1; /* class IN */

  int fd = socket(AF_INET, SOCK_DGRAM, 0);
  if (fd < 0) return -1;
  struct timeval tv = {3, 0};
  setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
  struct sockaddr_in sa;
  memset(&sa, 0, sizeof sa);
  sa.sin_family = AF_INET;
  sa.sin_port = htons(53);
  inet_pton(AF_INET, server, &sa.sin_addr);
  int ok = -1;
  for (int attempt = 0; attempt < 2 && ok; attempt++) {
    if (sendto(fd, q, n, 0, (struct sockaddr *)&sa, sizeof sa) < 0) break;
    ssize_t rl = recv(fd, r, sizeof r, 0);
    if (rl < 12 || r[0] != q[0] || r[1] != q[1]) continue;
    int qd = (r[4] << 8) | r[5], an = (r[6] << 8) | r[7];
    size_t off = 12;
    for (int i = 0; i < qd; i++) { /* skip questions */
      while (off < (size_t)rl && r[off]) {
        if ((r[off] & 0xc0) == 0xc0) { off++; break; }
        off += r[off] + 1;
      }
      off += 5;
    }
    for (int i = 0; i < an && off + 10 <= (size_t)rl; i++) {
      if ((r[off] & 0xc0) == 0xc0)
        off += 2;
      else {
        while (off < (size_t)rl && r[off]) off += r[off] + 1;
        off++;
      }
      if (off + 10 > (size_t)rl) break;
      int type = (r[off] << 8) | r[off + 1];
      int rdlen = (r[off + 8] << 8) | r[off + 9];
      off += 10;
      if (type == 1 && rdlen == 4 && off + 4 <= (size_t)rl) {
        memcpy(out, r + off, 4);
        ok = 0;
        break;
      }
      off += rdlen;
    }
  }
  close(fd);
  return ok;
}

static int resolve(const char *host, struct in_addr *out) {
  if (inet_pton(AF_INET, host, out) == 1) return 0;
  struct addrinfo hints, *res = NULL;
  memset(&hints, 0, sizeof hints);
  hints.ai_family = AF_INET;
  hints.ai_socktype = SOCK_STREAM;
  if (getaddrinfo(host, NULL, &hints, &res) == 0 && res) {
    *out = ((struct sockaddr_in *)res->ai_addr)->sin_addr;
    freeaddrinfo(res);
    return 0;
  }
  if (dns_udp_query(host, "1.1.1.1", out) == 0) return 0;
  if (dns_udp_query(host, "8.8.8.8", out) == 0) return 0;
  return -1;
}

/* --------------------------------------------------------------- TLS -- */

int mbedtls_hardware_poll(void *data, unsigned char *output, size_t len, size_t *olen) {
  (void)data;
  arc4random_buf(output, len);
  *olen = len;
  return 0;
}

typedef struct {
  mbedtls_entropy_context ent;
  mbedtls_ctr_drbg_context drbg;
  mbedtls_ssl_config conf;
  int ready;
} tls_ctx_t;

static int tls_ctx_init(tls_ctx_t *t) {
  mbedtls_entropy_init(&t->ent);
  mbedtls_ctr_drbg_init(&t->drbg);
  mbedtls_ssl_config_init(&t->conf);
  if (mbedtls_ctr_drbg_seed(&t->drbg, mbedtls_entropy_func, &t->ent,
                            (const unsigned char *)"ps5dl", 5))
    return -1;
  if (mbedtls_ssl_config_defaults(&t->conf, MBEDTLS_SSL_IS_CLIENT,
                                  MBEDTLS_SSL_TRANSPORT_STREAM,
                                  MBEDTLS_SSL_PRESET_DEFAULT))
    return -1;
  mbedtls_ssl_conf_authmode(&t->conf, G.insecure ? MBEDTLS_SSL_VERIFY_NONE
                                                  : MBEDTLS_SSL_VERIFY_REQUIRED);
  mbedtls_ssl_conf_ca_chain(&t->conf, &g_ca, NULL);
  mbedtls_ssl_conf_rng(&t->conf, mbedtls_ctr_drbg_random, &t->drbg);
  t->ready = 1;
  return 0;
}

static void tls_ctx_free(tls_ctx_t *t) {
  if (!t->ready) return;
  mbedtls_ssl_config_free(&t->conf);
  mbedtls_ctr_drbg_free(&t->drbg);
  mbedtls_entropy_free(&t->ent);
  t->ready = 0;
}

typedef struct {
  int fd;
  int tls;
  int ssl_on;
  mbedtls_ssl_context ssl;
} conn_t;

static int bio_send(void *ctx, const unsigned char *buf, size_t len) {
  int fd = *(int *)ctx;
  ssize_t n = send(fd, buf, len, 0);
  if (n < 0) {
    if (errno == EINTR) return MBEDTLS_ERR_SSL_WANT_WRITE;
    return MBEDTLS_ERR_NET_SEND_FAILED;
  }
  return (int)n;
}

static int bio_recv(void *ctx, unsigned char *buf, size_t len) {
  int fd = *(int *)ctx;
  ssize_t n = recv(fd, buf, len, 0);
  if (n < 0) {
    if (errno == EINTR) return MBEDTLS_ERR_SSL_WANT_READ;
    return MBEDTLS_ERR_NET_RECV_FAILED;
  }
  return (int)n;
}

static void conn_close(conn_t *c) {
  if (c->ssl_on) {
    mbedtls_ssl_free(&c->ssl);
    c->ssl_on = 0;
  }
  if (c->fd >= 0) close(c->fd);
  c->fd = -1;
}

static int conn_open(conn_t *c, const url_t *u, tls_ctx_t *t, char *err, size_t errsz) {
  c->fd = -1;
  c->ssl_on = 0;
  c->tls = u->tls;
  struct in_addr ip;
  if (resolve(u->host, &ip)) {
    snprintf(err, errsz, "can't look up %s", u->host);
    return E_NET;
  }
  c->fd = socket(AF_INET, SOCK_STREAM, 0);
  if (c->fd < 0) {
    snprintf(err, errsz, "socket: %s", strerror(errno));
    return E_NET;
  }
  struct timeval tv = {30, 0};
  setsockopt(c->fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
  setsockopt(c->fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
  int rcv = 1024 * 1024;
  setsockopt(c->fd, SOL_SOCKET, SO_RCVBUF, &rcv, sizeof rcv);
  struct sockaddr_in sa;
  memset(&sa, 0, sizeof sa);
  sa.sin_family = AF_INET;
  sa.sin_port = htons(u->port);
  sa.sin_addr = ip;
  if (connect(c->fd, (struct sockaddr *)&sa, sizeof sa)) {
    snprintf(err, errsz, "connect %s: %s", u->host, strerror(errno));
    conn_close(c);
    return E_NET;
  }
  if (!u->tls) return OK;
  if (!t->ready && tls_ctx_init(t)) {
    snprintf(err, errsz, "TLS setup failed");
    conn_close(c);
    return E_FATAL;
  }
  mbedtls_ssl_init(&c->ssl);
  c->ssl_on = 1;
  if (mbedtls_ssl_setup(&c->ssl, &t->conf) || mbedtls_ssl_set_hostname(&c->ssl, u->host)) {
    snprintf(err, errsz, "TLS setup failed");
    conn_close(c);
    return E_FATAL;
  }
  mbedtls_ssl_set_bio(&c->ssl, &c->fd, bio_send, bio_recv, NULL);
  int rc;
  while ((rc = mbedtls_ssl_handshake(&c->ssl)) != 0) {
    if (rc == MBEDTLS_ERR_SSL_WANT_READ || rc == MBEDTLS_ERR_SSL_WANT_WRITE) continue;
    char e[160];
    mbedtls_strerror(rc, e, sizeof e);
    uint32_t vr = mbedtls_ssl_get_verify_result(&c->ssl);
    if (vr && vr != (uint32_t)-1) {
      char vinfo[256];
      mbedtls_x509_crt_verify_info(vinfo, sizeof vinfo, "", vr);
      trim(vinfo);
      snprintf(err, errsz, "certificate check failed for %s (%s)", u->host, vinfo);
      conn_close(c);
      return E_FATAL;
    }
    snprintf(err, errsz, "TLS handshake with %s failed: %s", u->host, e);
    conn_close(c);
    return E_NET;
  }
  return OK;
}

static int conn_write(conn_t *c, const char *buf, size_t len) {
  size_t off = 0;
  while (off < len) {
    int n;
    if (c->tls) {
      n = mbedtls_ssl_write(&c->ssl, (const unsigned char *)buf + off, len - off);
      if (n == MBEDTLS_ERR_SSL_WANT_READ || n == MBEDTLS_ERR_SSL_WANT_WRITE) continue;
    } else {
      n = (int)send(c->fd, buf + off, len - off, 0);
      if (n < 0 && errno == EINTR) continue;
    }
    if (n <= 0) return -1;
    off += (size_t)n;
  }
  return 0;
}

/* >0 bytes, 0 end of stream, <0 error */
static int conn_read(conn_t *c, unsigned char *buf, size_t len) {
  for (;;) {
    int n;
    if (c->tls) {
      n = mbedtls_ssl_read(&c->ssl, buf, len);
      if (n == MBEDTLS_ERR_SSL_WANT_READ || n == MBEDTLS_ERR_SSL_WANT_WRITE ||
          n == MBEDTLS_ERR_SSL_RECEIVED_NEW_SESSION_TICKET)
        continue;
      if (n == MBEDTLS_ERR_SSL_PEER_CLOSE_NOTIFY) return 0;
      return n;
    }
    n = (int)recv(c->fd, buf, len, 0);
    if (n < 0 && errno == EINTR) continue;
    return n;
  }
}

/* -------------------------------------------------------------- HTTP -- */

typedef struct {
  int status;
  long long content_length;
  long long cr_start, cr_end, cr_total;
  int chunked;
  char location[URL_MAX];
  char content_type[128];
} resp_t;

static void parse_headers(char *h, resp_t *r) {
  r->status = 0;
  r->content_length = -1;
  r->cr_start = r->cr_end = r->cr_total = -1;
  r->chunked = 0;
  r->location[0] = 0;
  r->content_type[0] = 0;
  char *save = NULL;
  char *line = strtok_r(h, "\r\n", &save);
  if (line) sscanf(line, "HTTP/%*s %d", &r->status);
  while ((line = strtok_r(NULL, "\r\n", &save))) {
    char *colon = strchr(line, ':');
    if (!colon) continue;
    *colon = 0;
    char *v = colon + 1;
    while (*v == ' ' || *v == '\t') v++;
    if (!strcasecmp(line, "content-length"))
      r->content_length = atoll(v);
    else if (!strcasecmp(line, "content-range")) {
      long long a = -1, b = -1, t = -1;
      if (sscanf(v, "bytes %lld-%lld/%lld", &a, &b, &t) >= 2) {
        r->cr_start = a;
        r->cr_end = b;
        r->cr_total = t;
      } else if (sscanf(v, "bytes */%lld", &t) == 1)
        r->cr_total = t;
    } else if (!strcasecmp(line, "location"))
      snprintf(r->location, sizeof r->location, "%s", v);
    else if (!strcasecmp(line, "transfer-encoding") && strcasestr(v, "chunked"))
      r->chunked = 1;
    else if (!strcasecmp(line, "content-type"))
      snprintf(r->content_type, sizeof r->content_type, "%s", v);
  }
}

/* GET url with Range start-end (end < 0: open-ended). Follows redirects.
 * On OK the connection is positioned at the body; leftover[0..*lo) holds
 * body bytes already read together with the headers. */
static int http_get(const char *url_in, long long start, long long end, tls_ctx_t *t,
                    conn_t *c, resp_t *r, unsigned char *leftover, size_t *lo,
                    char *err, size_t errsz) {
  char *url = malloc(URL_MAX), *next = malloc(URL_MAX), *req = malloc(URL_MAX + 512);
  char *hbuf = malloc(65536);
  int rc = E_NET;
  snprintf(url, URL_MAX, "%s", url_in);
  for (int hop = 0; hop < 10; hop++) {
    url_t u;
    if (url_parse(url, &u)) {
      snprintf(err, errsz, "bad link: %.80s", url);
      rc = E_FATAL;
      break;
    }
    rc = conn_open(c, &u, t, err, errsz);
    if (rc) break;
    char hosthdr[300];
    if (u.port == (u.tls ? 443 : 80))
      snprintf(hosthdr, sizeof hosthdr, "%s", u.host);
    else
      snprintf(hosthdr, sizeof hosthdr, "%s:%d", u.host, u.port);
    char range[96];
    if (end >= 0)
      snprintf(range, sizeof range, "bytes=%lld-%lld", start, end);
    else
      snprintf(range, sizeof range, "bytes=%lld-", start);
    int rl = snprintf(req, URL_MAX + 512,
                      "GET %s HTTP/1.1\r\nHost: %s\r\nUser-Agent: ps5dl/" VERSION
                      "\r\nAccept: */*\r\nAccept-Encoding: identity\r\nRange: %s\r\n"
                      "Connection: close\r\n\r\n",
                      u.path, hosthdr, range);
    if (conn_write(c, req, (size_t)rl)) {
      snprintf(err, errsz, "send to %s failed", u.host);
      conn_close(c);
      rc = E_NET;
      break;
    }
    size_t hl = 0;
    char *body = NULL;
    while (hl < 65535) {
      int n = conn_read(c, (unsigned char *)hbuf + hl, 65535 - hl);
      if (n <= 0) break;
      hl += (size_t)n;
      hbuf[hl] = 0;
      if ((body = strstr(hbuf, "\r\n\r\n"))) break;
    }
    if (!body) {
      snprintf(err, errsz, "no answer from %s", u.host);
      conn_close(c);
      rc = E_NET;
      break;
    }
    size_t head_len = (size_t)(body - hbuf) + 4;
    *lo = hl - head_len;
    if (*lo) memcpy(leftover, hbuf + head_len, *lo);
    hbuf[head_len] = 0;
    parse_headers(hbuf, r);
    if (r->status >= 300 && r->status < 400 && r->location[0]) {
      conn_close(c);
      url_join(url, r->location, next, URL_MAX);
      snprintf(url, URL_MAX, "%s", next);
      continue;
    }
    if (r->status == 401 || r->status == 403 || r->status == 404 || r->status == 410 ||
        r->status == 498) {
      conn_close(c);
      snprintf(err, errsz, "server answered %d (link expired?)", r->status);
      rc = E_EXPIRED;
      break;
    }
    if (r->status == 416) {
      conn_close(c);
      snprintf(err, errsz, "server answered 416 (range not available)");
      rc = E_FATAL;
      break;
    }
    if (r->status != 200 && r->status != 206) {
      conn_close(c);
      snprintf(err, errsz, "server answered %d", r->status);
      rc = E_NET;
      break;
    }
    if (!strncasecmp(r->content_type, "text/html", 9)) {
      conn_close(c);
      snprintf(err, errsz, "link returned a web page, not the file (expired?)");
      rc = E_EXPIRED;
      break;
    }
    if (r->chunked) {
      conn_close(c);
      snprintf(err, errsz, "server uses chunked transfer; not supported");
      rc = E_FATAL;
      break;
    }
    rc = OK;
    break;
  }
  free(url);
  free(next);
  free(req);
  free(hbuf);
  return rc;
}

/* ------------------------------------------------- state & progress -- */

static long long chunk_end(long long k) {
  long long e = (k + 1) * CHUNK;
  return e > G.total ? G.total : e;
}

static void mark_chunk(long long k) {
  if (!G.ranged || k < 0 || k >= G.nchunks || G.chunk_done[k]) return;
  G.chunk_done[k] = 1;
  unsigned char one = 1;
  if (pwrite(G.state_fd, &one, 1, STATE_HDR + k) != 1) logmsg("warning: can't update resume file");
}

static void add_done(long long n) {
  pthread_mutex_lock(&G.mu);
  G.done += n;
  pthread_mutex_unlock(&G.mu);
}

static int should_stop(void) {
  return G.stop || G.fatal;
}

static void set_fatal(const char *msg) {
  pthread_mutex_lock(&G.mu);
  if (!G.fatal) {
    G.fatal = 1;
    snprintf(G.msg, sizeof G.msg, "%s", msg);
  }
  pthread_cond_broadcast(&G.cv);
  pthread_mutex_unlock(&G.mu);
}

/* Probe the size of a link. Returns OK and sets *total / *ranged. */
static int probe(const char *url, tls_ctx_t *t, long long *total, int *ranged, char *err,
                 size_t errsz) {
  conn_t c;
  resp_t r;
  unsigned char *lo = malloc(65536);
  size_t lol = 0;
  int rc = http_get(url, 0, 0, t, &c, &r, lo, &lol, err, errsz);
  free(lo);
  if (rc) return rc;
  conn_close(&c);
  if (r.status == 206 && r.cr_total > 0) {
    *total = r.cr_total;
    *ranged = 1;
    return OK;
  }
  if (r.status == 200 && r.content_length > 0) {
    *total = r.content_length;
    *ranged = 0;
    return OK;
  }
  snprintf(err, errsz, "couldn't tell the file size (status %d)", r.status);
  return E_FATAL;
}

/* Called by a worker that got E_EXPIRED with link generation gen.
 * Returns when a fresh link for the same file is in place (or on stop). */
static void wait_for_fresh_link(int gen, tls_ctx_t *t) {
  pthread_mutex_lock(&G.mu);
  if (G.url_gen != gen) {
    pthread_mutex_unlock(&G.mu);
    return;
  }
  if (!G.expired) {
    G.expired = 1;
    snprintf(G.msg, sizeof G.msg, "link expired - waiting for a fresh link for the same file");
    logmsg("link expired; waiting for a fresh link in the job file");
    notify("ps5dl: link expired - paused.\nGive it a fresh link to continue.");
  }
  if (G.refresher) {
    while (G.url_gen == gen && !should_stop()) {
      struct timespec ts;
      clock_gettime(CLOCK_REALTIME, &ts);
      ts.tv_sec += 2;
      pthread_cond_timedwait(&G.cv, &G.mu, &ts);
    }
    pthread_mutex_unlock(&G.mu);
    return;
  }
  G.refresher = 1;
  pthread_mutex_unlock(&G.mu);

  char *cand = malloc(URL_MAX), *tried = malloc(URL_MAX);
  tried[0] = 0;
  while (!should_stop()) {
    sleep_s(2);
    if (read_job(cand, URL_MAX)) continue;
    pthread_mutex_lock(&G.mu);
    int same = !strcmp(cand, G.url);
    pthread_mutex_unlock(&G.mu);
    if (same || !strcmp(cand, tried)) continue;
    snprintf(tried, URL_MAX, "%s", cand);
    long long tot = 0;
    int rg = 0;
    char err[256];
    int rc = probe(cand, t, &tot, &rg, err, sizeof err);
    if (rc) {
      logmsg("new link doesn't work yet: %s", err);
      continue;
    }
    if (tot != G.total) {
      logmsg("new link is a different file (%lld bytes, expected %lld)", tot, G.total);
      notify("ps5dl: that link is a different file - waiting for the right one");
      continue;
    }
    pthread_mutex_lock(&G.mu);
    snprintf(G.url, URL_MAX, "%s", cand);
    G.url_gen++;
    G.expired = 0;
    G.refresher = 0;
    G.msg[0] = 0;
    pthread_cond_broadcast(&G.cv);
    pthread_mutex_unlock(&G.mu);
    logmsg("fresh link accepted, continuing");
    notify("ps5dl: fresh link accepted, continuing");
    break;
  }
  pthread_mutex_lock(&G.mu);
  G.refresher = 0;
  pthread_cond_broadcast(&G.cv);
  pthread_mutex_unlock(&G.mu);
  free(cand);
  free(tried);
}

/* ------------------------------------------------------------ worker -- */

typedef struct {
  long long a, b; /* byte range [a, b) */
} run_t;

typedef struct {
  int id;
  run_t *runs;
  int nruns;
  tls_ctx_t tls;
} worker_t;

static void download_range(worker_t *w, long long pos, long long end, unsigned char *buf) {
  int failures = 0;
  while (pos < end && !should_stop()) {
    pthread_mutex_lock(&G.mu);
    while (G.expired && !should_stop()) {
      struct timespec ts;
      clock_gettime(CLOCK_REALTIME, &ts);
      ts.tv_sec += 2;
      pthread_cond_timedwait(&G.cv, &G.mu, &ts);
    }
    char *url = malloc(URL_MAX);
    snprintf(url, URL_MAX, "%s", G.url);
    int gen = G.url_gen;
    pthread_mutex_unlock(&G.mu);
    if (should_stop()) {
      free(url);
      break;
    }

    conn_t c;
    resp_t r;
    size_t lol = 0;
    char err[300];
    int rc = http_get(url, pos, G.ranged ? end - 1 : -1, &w->tls, &c, &r, buf, &lol, err,
                      sizeof err);
    free(url);
    if (rc == E_EXPIRED) {
      wait_for_fresh_link(gen, &w->tls);
      continue;
    }
    if (rc == E_FATAL) {
      set_fatal(err);
      break;
    }
    if (rc == E_NET) {
      failures++;
      if (failures > 60) {
        set_fatal(err);
        break;
      }
      double wait = failures < 5 ? 1 << failures : 30;
      logmsg("conn %d: %s; retrying in %.0fs", w->id, err, wait);
      for (double s = 0; s < wait && !should_stop(); s += 0.5) sleep_s(0.5);
      continue;
    }
    if (G.ranged && (r.status != 206 || r.cr_start != pos)) {
      int whole = (r.status == 200 && pos == 0 && end == G.total);
      if (!whole) {
        conn_close(&c);
        set_fatal("server stopped honouring Range requests");
        break;
      }
    }
    /* stream body */
    long long want = end - pos;
    size_t avail = lol;
    int stream_err = 0;
    while (want > 0 && !should_stop()) {
      if (!avail) {
        int n = conn_read(&c, buf, BUF_SIZE);
        if (n <= 0) {
          stream_err = 1;
          break;
        }
        avail = (size_t)n;
      }
      size_t take = avail > (size_t)want ? (size_t)want : avail;
      size_t off = 0;
      while (off < take) {
        ssize_t wn = pwrite(G.out_fd, buf + off, take - off, pos + (long long)off);
        if (wn <= 0) {
          char m[1200];
          snprintf(m, sizeof m, "can't write to %s: %s", g_out, strerror(errno));
          set_fatal(m);
          stream_err = 2;
          break;
        }
        off += (size_t)wn;
      }
      if (stream_err) break;
      long long before = pos;
      pos += (long long)take;
      want -= (long long)take;
      add_done((long long)take);
      for (long long k = before / CHUNK; k < G.nchunks && chunk_end(k) <= pos; k++)
        if (chunk_end(k) > before) mark_chunk(k);
      avail = 0; /* buf fully consumed (take == avail unless want ran out) */
      failures = 0;
    }
    conn_close(&c);
    if (stream_err == 1 && pos < end) {
      failures++;
      logmsg("conn %d: connection dropped at %lld; reconnecting", w->id, pos);
      if (!G.ranged) {
        set_fatal("connection dropped and this server can't resume");
        break;
      }
      sleep_s(1);
    }
  }
}

static void *worker_main(void *arg) {
  worker_t *w = arg;
  unsigned char *buf = malloc(BUF_SIZE);
  for (int i = 0; i < w->nruns && !should_stop(); i++)
    download_range(w, w->runs[i].a, w->runs[i].b, buf);
  free(buf);
  tls_ctx_free(&w->tls);
  pthread_mutex_lock(&G.mu);
  G.active_workers--;
  pthread_cond_broadcast(&G.cv);
  pthread_mutex_unlock(&G.mu);
  return NULL;
}

/* ------------------------------------------------------------ status -- */

enum { R_DONE = 1, R_FAILED, R_STOP_ALL, R_SKIPPED, R_EXPIRED };

static pthread_mutex_t st_mu = PTHREAD_MUTEX_INITIALIZER;
static char g_state[32] = "starting";
static double g_speed;
static long long g_beat;
static char g_jobid[32];
static int g_pending;

static const char *base_name(const char *p) {
  const char *s = strrchr(p, '/');
  return s ? s + 1 : p;
}

/* Written every second by the status thread, and on every state change. */
static void write_status(void) {
  pthread_mutex_lock(&st_mu);
  char tmp[700];
  snprintf(tmp, sizeof tmp, "%s.tmp", p_status);
  FILE *f = fopen(tmp, "w");
  if (f) {
    pthread_mutex_lock(&G.mu);
    fprintf(f,
            "state=%s\njob=%s\nname=%s\ndone=%lld\ntotal=%lld\nspeed=%.0f\nconnections=%d\n"
            "out=%s\npending=%d\nbeat=%lld\nmsg=%s\nversion=" VERSION "\n",
            g_state, g_jobid, base_name(g_out), G.done, G.total, g_speed, g_conns, g_out,
            g_pending, ++g_beat, G.msg);
    pthread_mutex_unlock(&G.mu);
    fclose(f);
    rename(tmp, p_status);
  }
  pthread_mutex_unlock(&st_mu);
}

static void set_state(const char *state) {
  pthread_mutex_lock(&st_mu);
  snprintf(g_state, sizeof g_state, "%s", state);
  pthread_mutex_unlock(&st_mu);
  write_status();
}

static void status_msg(const char *state, const char *fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  pthread_mutex_lock(&G.mu);
  vsnprintf(G.msg, sizeof G.msg, fmt, ap);
  pthread_mutex_unlock(&G.mu);
  va_end(ap);
  set_state(state);
}

static void *status_thread(void *arg) {
  (void)arg;
  for (;;) {
    sleep_s(1);
    write_status();
  }
  return NULL;
}

static void human(long long n, char *out, size_t sz) {
  const char *u[] = {"B", "KB", "MB", "GB", "TB"};
  double d = (double)n;
  int i = 0;
  while (d >= 1024 && i < 4) {
    d /= 1024;
    i++;
  }
  snprintf(out, sz, "%.1f %s", d, u[i]);
}

/* ------------------------------------------------------------- queue -- */

/* "0007.job" with ext ".job" -> 7; anything else -> -1 */
static int job_num(const char *name, const char *ext) {
  const char *p = name;
  int n = 0, digits = 0;
  while (*p >= '0' && *p <= '9') {
    n = n * 10 + (*p - '0');
    p++;
    digits++;
  }
  if (!digits || digits > 8 || strcmp(p, ext)) return -1;
  return n;
}

/* Count files with this extension (excluding number `exclude`); *lowest gets
 * the smallest number found, or -1. */
static int scan_queue(const char *ext, int exclude, int *lowest) {
  int count = 0, low = -1;
  DIR *d = opendir(p_queue);
  if (!d) {
    if (lowest) *lowest = -1;
    return 0;
  }
  struct dirent *e;
  while ((e = readdir(d))) {
    int n = job_num(e->d_name, ext);
    if (n < 0 || n == exclude) continue;
    count++;
    if (low < 0 || n < low) low = n;
  }
  closedir(d);
  if (lowest) *lowest = low;
  return count;
}

static void job_path(int num, const char *ext, char *out, size_t sz) {
  snprintf(out, sz, "%s/%04d%s", p_queue, num, ext);
}

static void job_move(int num, const char *ext) {
  char from[700], to[700];
  job_path(num, ".job", from, sizeof from);
  job_path(num, ext, to, sizeof to);
  rename(from, to);
}

/* ------------------------------------------------------------ one job -- */

static void reset_job_state(void) {
  pthread_mutex_lock(&G.mu);
  G.url[0] = 0;
  G.url_gen = 0;
  G.expired = 0;
  G.refresher = 0;
  G.stop = 0;
  G.fatal = 0;
  G.msg[0] = 0;
  G.total = 0;
  G.done = 0;
  G.out_fd = -1;
  G.state_fd = -1;
  G.chunk_done = NULL;
  G.nchunks = 0;
  G.ranged = 0;
  G.insecure = 0;
  G.active_workers = 0;
  G.reason = 0;
  pthread_mutex_unlock(&G.mu);
  g_out[0] = 0;
  g_cafile[0] = 0;
  g_conns = 8;
  g_speed = 0;
}

/* Wait (before downloading) while the link is expired. Returns 0 when the
 * job file has a new link to try, or an R_* code to leave this job. */
static int wait_expired_at_start(int num) {
  char *cand = malloc(URL_MAX);
  int r = 0;
  for (;;) {
    sleep_s(2);
    if (file_exists(p_stop)) { r = R_STOP_ALL; break; }
    if (file_exists(p_skip)) { unlink(p_skip); r = R_SKIPPED; break; }
    g_pending = scan_queue(".job", num, NULL);
    if (g_pending > 0) { r = R_EXPIRED; break; }
    if (!read_job(cand, URL_MAX) && strcmp(cand, G.url)) {
      snprintf(G.url, URL_MAX, "%s", cand);
      break;
    }
  }
  free(cand);
  return r;
}

static int run_job(int num) {
  reset_job_state();
  job_path(num, ".job", p_job, sizeof p_job);
  snprintf(g_jobid, sizeof g_jobid, "%04d", num);
  char *url = malloc(URL_MAX);
  if (read_job(url, URL_MAX) || !g_out[0]) {
    free(url);
    status_msg("starting", "job %04d has no url= or out= line", num);
    logmsg("job %04d: missing url= or out=", num);
    return R_FAILED;
  }
  snprintf(G.url, URL_MAX, "%s", url);
  free(url);
  if (g_cafile[0]) {
    FILE *cf = fopen(g_cafile, "rb");
    if (cf) {
      unsigned char *cb = malloc(1 << 20);
      size_t n = fread(cb, 1, (1 << 20) - 1, cf);
      cb[n] = 0;
      fclose(cf);
      if (mbedtls_x509_crt_parse(&g_ca, cb, n + 1) < 0) logmsg("warning: can't parse %s", g_cafile);
      free(cb);
    }
  }
  const char *name = base_name(g_out);
  g_pending = scan_queue(".job", num, NULL);
  logmsg("job %04d: %s", num, g_out);
  status_msg("starting", "checking the link");
  if (g_pending)
    notify("ps5dl: starting %s\n(%d more in the queue)", name, g_pending);
  else
    notify("ps5dl: starting %s", name);

  /* probe the size */
  tls_ctx_t probe_tls;
  memset(&probe_tls, 0, sizeof probe_tls);
  long long total = 0;
  int ranged = 0;
  for (int attempt = 0;; attempt++) {
    char err[300];
    int rc = probe(G.url, &probe_tls, &total, &ranged, err, sizeof err);
    if (rc == OK) break;
    if (rc == E_EXPIRED) {
      g_pending = scan_queue(".job", num, NULL);
      if (g_pending > 0) {
        logmsg("job %04d: %s; moving on to the next game", num, err);
        notify("ps5dl: link for %s expired - starting the next game.\nRelink it to come back to it.", name);
        tls_ctx_free(&probe_tls);
        return R_EXPIRED;
      }
      status_msg("expired", "link expired - waiting for a fresh link for %s", name);
      notify("ps5dl: link for %s expired - paused.\nGive it a fresh link to continue.", name);
      int r = wait_expired_at_start(num);
      if (r) {
        tls_ctx_free(&probe_tls);
        return r;
      }
      status_msg("starting", "checking the new link");
      attempt = -1;
      continue;
    }
    if (rc == E_FATAL || attempt >= 5) {
      status_msg("starting", "%s", err);
      notify("ps5dl: %s failed: %s", name, err);
      logmsg("job %04d failed: %s", num, err);
      tls_ctx_free(&probe_tls);
      return R_FAILED;
    }
    logmsg("probe failed (%s); retrying", err);
    sleep_s(2);
  }
  tls_ctx_free(&probe_tls);
  G.total = total;
  G.ranged = ranged;
  char hs[32];
  human(total, hs, sizeof hs);
  logmsg("file size %s (%lld bytes), %s", hs, total, ranged ? "resumable" : "NOT resumable");

  /* resume state */
  char p_state[1100];
  snprintf(p_state, sizeof p_state, "%s.ps5dl", g_out);
  {
    char dir[1024];
    snprintf(dir, sizeof dir, "%s", g_out);
    char *sl = strrchr(dir, '/');
    if (sl && sl != dir) {
      *sl = 0;
      mkdirs(dir);
    }
  }
  G.nchunks = (total + CHUNK - 1) / CHUNK;
  G.chunk_done = calloc((size_t)(G.nchunks ? G.nchunks : 1), 1);
  int resuming = 0;
  if (ranged) {
    int sfd = open(p_state, O_RDWR);
    if (sfd >= 0) {
      unsigned char hdr[STATE_HDR];
      long long st_total = -1, st_chunk = -1;
      if (pread(sfd, hdr, STATE_HDR, 0) == STATE_HDR && !memcmp(hdr, STATE_MAGIC, 8)) {
        memcpy(&st_total, hdr + 8, 8);
        memcpy(&st_chunk, hdr + 16, 8);
      }
      if (st_total == total && st_chunk == CHUNK && file_exists(g_out)) {
        ssize_t got = pread(sfd, G.chunk_done, (size_t)G.nchunks, STATE_HDR);
        (void)got;
        G.state_fd = sfd;
        resuming = 1;
      } else
        close(sfd);
    }
    if (!resuming) {
      G.state_fd = open(p_state, O_RDWR | O_CREAT | O_TRUNC, 0666);
      unsigned char hdr[STATE_HDR];
      memcpy(hdr, STATE_MAGIC, 8);
      long long ch = CHUNK;
      memcpy(hdr + 8, &total, 8);
      memcpy(hdr + 16, &ch, 8);
      if (G.state_fd < 0 || pwrite(G.state_fd, hdr, STATE_HDR, 0) != STATE_HDR ||
          pwrite(G.state_fd, G.chunk_done, (size_t)G.nchunks, STATE_HDR) !=
              (ssize_t)G.nchunks) {
        status_msg("starting", "can't create %s", p_state);
        notify("ps5dl: can't create the resume file next to %s", g_out);
        if (G.state_fd >= 0) close(G.state_fd);
        free(G.chunk_done);
        return R_FAILED;
      }
    }
  }
  G.out_fd = open(g_out, O_RDWR | O_CREAT | (resuming ? 0 : O_TRUNC), 0666);
  if (G.out_fd < 0) {
    status_msg("starting", "can't open %s: %s", g_out, strerror(errno));
    notify("ps5dl: can't write %s", g_out);
    if (G.state_fd >= 0) close(G.state_fd);
    free(G.chunk_done);
    return R_FAILED;
  }

  /* what's left, split across connections */
  long long left = 0;
  run_t *runs = malloc(sizeof(run_t) * (size_t)(G.nchunks + 1));
  int nruns = 0;
  if (ranged) {
    for (long long k = 0; k < G.nchunks;) {
      if (G.chunk_done[k]) {
        G.done += chunk_end(k) - k * CHUNK;
        k++;
        continue;
      }
      long long s = k;
      while (k < G.nchunks && !G.chunk_done[k]) k++;
      runs[nruns].a = s * CHUNK;
      runs[nruns].b = chunk_end(k - 1);
      left += runs[nruns].b - runs[nruns].a;
      nruns++;
    }
  } else {
    g_conns = 1;
    runs[0].a = 0;
    runs[0].b = total;
    nruns = total > 0 ? 1 : 0;
    left = total;
  }
  if (resuming) {
    human(G.done, hs, sizeof hs);
    logmsg("resuming: %s already done", hs);
    if (G.done > 0) notify("ps5dl: resuming %s (%s already done)", name, hs);
  }

  int nworkers = g_conns;
  long long chunks_left = (left + CHUNK - 1) / CHUNK;
  if (chunks_left < nworkers) nworkers = (int)(chunks_left ? chunks_left : 1);
  worker_t *ws = calloc((size_t)nworkers, sizeof(worker_t));
  for (int i = 0; i < nworkers; i++) {
    ws[i].id = i + 1;
    ws[i].runs = malloc(sizeof(run_t) * (size_t)(nruns + nworkers + 1));
  }
  {
    long long per = ((left / nworkers) / CHUNK + 1) * CHUNK;
    if (!ranged) per = left;
    int w = 0;
    long long have = 0;
    for (int i = 0; i < nruns; i++) {
      long long a = runs[i].a, b = runs[i].b;
      while (a < b) {
        long long room = per - have;
        if (w == nworkers - 1) room = b - a;
        long long take = b - a < room ? b - a : room;
        ws[w].runs[ws[w].nruns].a = a;
        ws[w].runs[ws[w].nruns].b = a + take;
        ws[w].nruns++;
        a += take;
        have += take;
        if (have >= per && w < nworkers - 1) {
          w++;
          have = 0;
        }
      }
    }
  }
  free(runs);

  G.msg[0] = 0;
  set_state("downloading");
  G.active_workers = nworkers;
  pthread_t th[MAX_CONN];
  pthread_attr_t attr;
  pthread_attr_init(&attr);
  pthread_attr_setstacksize(&attr, 1024 * 1024);
  for (int i = 0; i < nworkers; i++) {
    if (pthread_create(&th[i], &attr, worker_main, &ws[i])) {
      pthread_mutex_lock(&G.mu);
      G.active_workers--;
      pthread_mutex_unlock(&G.mu);
      th[i] = 0;
      logmsg("couldn't start connection %d", i + 1);
    }
  }
  logmsg("downloading with %d connection(s)", nworkers);

  /* monitor */
  double t0 = now_s(), last_sync = t0, last_note = t0;
  double hist_t[16];
  long long hist_d[16];
  int hn = 0;
  int last_decile = (int)(total ? G.done * 10 / total : 0);
  for (;;) {
    sleep_s(1);
    g_pending = scan_queue(".job", num, NULL);
    int want_stop = 0;
    if (file_exists(p_stop)) want_stop = R_STOP_ALL;
    if (file_exists(p_skip)) {
      unlink(p_skip);
      want_stop = R_SKIPPED;
      logmsg("skipping %s", name);
    }
    pthread_mutex_lock(&G.mu);
    if (!want_stop && G.expired && g_pending > 0) {
      want_stop = R_EXPIRED;
    }
    if (want_stop && !G.stop) {
      G.stop = 1;
      G.reason = want_stop;
      pthread_cond_broadcast(&G.cv);
    }
    int active = G.active_workers;
    long long done = G.done;
    int expired = G.expired;
    pthread_mutex_unlock(&G.mu);
    double t = now_s();
    hist_t[hn % 16] = t;
    hist_d[hn % 16] = done;
    hn++;
    int oldest = hn > 10 ? (hn - 10) % 16 : 0;
    double dt = t - hist_t[oldest];
    g_speed = dt > 0 ? (double)(done - hist_d[oldest]) / dt : 0;
    if (!active) break;
    set_state(expired ? "expired" : (G.stop ? "stopping" : "downloading"));
    if (t - last_sync > 10) {
      if (G.state_fd >= 0) fsync(G.state_fd);
      last_sync = t;
    }
    int dec = (int)(total ? done * 10 / total : 0);
    if (!expired && (dec > last_decile || t - last_note > 300)) {
      last_decile = dec > last_decile ? dec : last_decile;
      last_note = t;
      char a[32], b[32], sp[32];
      human(done, a, sizeof a);
      human(total, b, sizeof b);
      human((long long)g_speed, sp, sizeof sp);
      notify("ps5dl: %s %d%%\n%s / %s  (%s/s)", name, (int)(total ? done * 100 / total : 0),
             a, b, sp);
    }
  }
  for (int i = 0; i < nworkers; i++)
    if (th[i]) pthread_join(th[i], NULL);
  for (int i = 0; i < nworkers; i++) free(ws[i].runs);
  free(ws);
  g_speed = 0;

  fsync(G.out_fd);
  close(G.out_fd);
  G.out_fd = -1;
  long long missing = 0;
  if (G.ranged) {
    fsync(G.state_fd);
    for (long long k = 0; k < G.nchunks; k++)
      if (!G.chunk_done[k]) missing++;
  }
  free(G.chunk_done);
  G.chunk_done = NULL;
  double took = now_s() - t0;

  if (G.fatal) {
    if (G.state_fd >= 0) close(G.state_fd);
    logmsg("job %04d failed: %s", num, G.msg);
    notify("ps5dl: %s failed: %s", name, G.msg);
    return R_FAILED;
  }
  if (G.stop || missing) {
    if (G.state_fd >= 0) close(G.state_fd);
    int r = G.reason ? G.reason : R_STOP_ALL;
    if (r == R_EXPIRED) {
      logmsg("job %04d: link expired; moving on, progress kept", num);
      notify("ps5dl: link for %s expired - progress kept.\nStarting the next game; relink it to "
             "come back.", name);
    }
    if (r == R_SKIPPED) notify("ps5dl: skipped %s (progress kept)", name);
    return r;
  }
  if (G.ranged) {
    close(G.state_fd);
    unlink(p_state);
  }
  G.state_fd = -1;
  human(total, hs, sizeof hs);
  logmsg("job %04d done: %s in %.0f s", num, hs, took);
  g_pending = scan_queue(".job", num, NULL);
  if (g_pending)
    notify("ps5dl: %s complete! (%s)\nStarting the next one.", name, hs);
  else
    notify("ps5dl: %s complete! (%s)", name, hs);
  return R_DONE;
}

/* ------------------------------------------------------------ web page -- */

/* A tiny HTTP server for the page in webui.html: GET / serves it, GET
 * /api/state reports progress and the queue as JSON, and POST /api/<action>
 * changes the queue the same way the desktop app does over FTP (job files
 * written to .tmp, then renamed). One request at a time, which is plenty. */

static const char *const EXTS[] = {".job", ".done", ".failed", ".skipped", ".expired"};
#define N_EXTS 5

typedef struct {
  int num;
  int ext; /* index into EXTS */
} qent_t;

static int qent_cmp(const void *a, const void *b) {
  return ((const qent_t *)a)->num - ((const qent_t *)b)->num;
}

/* Every queue entry, sorted by number. Caller frees *out. */
static int list_queue(qent_t **out) {
  int n = 0, cap = 32;
  qent_t *v = malloc(sizeof(qent_t) * (size_t)cap);
  DIR *d = opendir(p_queue);
  struct dirent *e;
  while (d && v && (e = readdir(d))) {
    for (int i = 0; i < N_EXTS; i++) {
      int num = job_num(e->d_name, EXTS[i]);
      if (num < 0) continue;
      if (n == cap) {
        qent_t *nv = realloc(v, sizeof(qent_t) * (size_t)cap * 2);
        if (!nv) goto out; /* list what we have */
        v = nv;
        cap *= 2;
      }
      v[n].num = num;
      v[n].ext = i;
      n++;
      break;
    }
  }
out:
  if (d) closedir(d);
  if (v) qsort(v, (size_t)n, sizeof(qent_t), qent_cmp);
  *out = v;
  return v ? n : 0;
}

/* The value of `key` in a job file ("" if missing). */
static void job_get(const char *path, const char *key, char *out, size_t sz) {
  out[0] = 0;
  FILE *f = fopen(path, "r");
  if (!f) return;
  char *line = malloc(URL_MAX + 64);
  size_t kl = strlen(key);
  while (line && fgets(line, URL_MAX + 64, f)) {
    if (!strncmp(line, key, kl) && line[kl] == '=') {
      trim(line);
      snprintf(out, sz, "%s", line + kl + 1);
      break;
    }
  }
  free(line);
  fclose(f);
}

/* Writes path.tmp, then renames it, so the downloader never sees half a file. */
static int put_file(const char *path, const char *data, size_t len) {
  char tmp[800];
  snprintf(tmp, sizeof tmp, "%s.tmp", path);
  int fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0666);
  if (fd < 0) return -1;
  ssize_t w = write(fd, data, len);
  close(fd);
  if (w != (ssize_t)len || rename(tmp, path)) {
    unlink(tmp);
    return -1;
  }
  return 0;
}

/* A growing string. */
typedef struct {
  char *p;
  size_t n, cap;
} sb_t;

static void sb_add(sb_t *b, const char *s, size_t len) {
  if (b->n + len + 1 > b->cap) {
    size_t cap = b->cap ? b->cap : 4096;
    while (b->n + len + 1 > cap) cap *= 2;
    char *np = realloc(b->p, cap);
    if (!np) return;
    b->p = np;
    b->cap = cap;
  }
  memcpy(b->p + b->n, s, len);
  b->n += len;
  b->p[b->n] = 0;
}

static void sb_printf(sb_t *b, const char *fmt, ...) {
  char tmp[512];
  va_list ap;
  va_start(ap, fmt);
  int n = vsnprintf(tmp, sizeof tmp, fmt, ap);
  va_end(ap);
  if (n > 0) sb_add(b, tmp, (size_t)n < sizeof tmp ? (size_t)n : sizeof tmp - 1);
}

/* "key":"value" with the value escaped for JSON. */
static void sb_json(sb_t *b, const char *key, const char *s) {
  sb_printf(b, "\"%s\":\"", key);
  for (; *s; s++) {
    unsigned char c = (unsigned char)*s;
    if (c == '"' || c == '\\')
      sb_printf(b, "\\%c", c);
    else if (c < 0x20)
      sb_printf(b, "\\u%04x", c);
    else
      sb_add(b, (const char *)&c, 1);
  }
  sb_add(b, "\"", 1);
}

static int hexval(int c) {
  if (c >= '0' && c <= '9') return c - '0';
  if (c >= 'a' && c <= 'f') return c - 'a' + 10;
  if (c >= 'A' && c <= 'F') return c - 'A' + 10;
  return -1;
}

/* The value of `key` in a form-encoded body, decoded ("" if missing). */
static void form_get(const char *body, const char *key, char *out, size_t sz) {
  size_t kl = strlen(key), o = 0;
  for (const char *p = body; p && *p; p = strchr(p, '&') ? strchr(p, '&') + 1 : NULL) {
    if (strncmp(p, key, kl) || p[kl] != '=') continue;
    for (const char *s = p + kl + 1; *s && *s != '&' && o + 1 < sz; s++) {
      if (*s == '+')
        out[o++] = ' ';
      else if (*s == '%' && hexval(s[1]) >= 0 && hexval(s[2]) >= 0) {
        out[o++] = (char)(hexval(s[1]) * 16 + hexval(s[2]));
        s += 2;
      } else
        out[o++] = *s;
    }
    break;
  }
  out[o] = 0;
}

static int has_ctrl(const char *s, int allow_space) {
  for (; *s; s++)
    if ((unsigned char)*s < 0x20 || *s == 0x7f || (!allow_space && *s == ' ')) return 1;
  return 0;
}

/* The current game, if one is being worked on (like the app's "busy"). */
static int busy_job(void) {
  pthread_mutex_lock(&st_mu);
  int busy = !strcmp(g_state, "downloading") || !strcmp(g_state, "starting") ||
             !strcmp(g_state, "expired") || !strcmp(g_state, "stopping");
  int num = busy && g_jobid[0] ? atoi(g_jobid) : -1;
  pthread_mutex_unlock(&st_mu);
  return num;
}

static char web_err[600];
static const char *fail(const char *fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  vsnprintf(web_err, sizeof web_err, fmt, ap);
  va_end(ap);
  return web_err;
}

static void web_state(sb_t *b) {
  char state[32], jobid[32], msg[512], out[1024];
  pthread_mutex_lock(&st_mu);
  pthread_mutex_lock(&G.mu);
  snprintf(state, sizeof state, "%s", g_state);
  snprintf(jobid, sizeof jobid, "%s", g_jobid);
  double speed = g_speed;
  long long done = G.done, total = G.total;
  snprintf(msg, sizeof msg, "%s", G.msg);
  snprintf(out, sizeof out, "%s", g_out);
  int conns = g_conns;
  pthread_mutex_unlock(&G.mu);
  pthread_mutex_unlock(&st_mu);

  sb_printf(b, "{\"version\":\"" VERSION "\",");
  sb_json(b, "state", state);
  sb_printf(b, ",\"paused\":%s,\"job\":%d,", file_exists(p_stop) ? "true" : "false",
            jobid[0] ? atoi(jobid) : 0);
  sb_json(b, "name", base_name(out));
  sb_printf(b, ",\"done\":%lld,\"total\":%lld,\"speed\":%.0f,\"connections\":%d,", done, total,
            speed, conns);
  sb_json(b, "msg", msg);
  sb_printf(b, ",\"jobs\":[");
  qent_t *q;
  int n = list_queue(&q);
  char path[700], *val = malloc(1024);
  for (int i = 0; i < n && val; i++) {
    job_path(q[i].num, EXTS[q[i].ext], path, sizeof path);
    static const char *const names[] = {"queued", "done", "failed", "skipped", "expired"};
    sb_printf(b, "%s{\"num\":%d,\"state\":\"%s\",", i ? "," : "", q[i].num, names[q[i].ext]);
    job_get(path, "out", val, 1024);
    sb_json(b, "out", val);
    sb_add(b, ",", 1);
    job_get(path, "error", val, 1024);
    sb_json(b, "error", val);
    sb_add(b, "}", 1);
  }
  free(val);
  free(q);
  sb_add(b, "]}", 2);
}

static const char *web_add(const char *body, sb_t *res) {
  char *url = malloc(URL_MAX), out[1024], cs[16];
  const char *err = NULL;
  qent_t *q = NULL;
  if (!url) return "out of memory";
  form_get(body, "url", url, URL_MAX);
  form_get(body, "out", out, sizeof out);
  form_get(body, "connections", cs, sizeof cs);
  int conns = cs[0] ? atoi(cs) : 8;
  if (conns < 1) conns = 1;
  if (conns > MAX_CONN) conns = MAX_CONN;
  if ((strncasecmp(url, "http://", 7) && strncasecmp(url, "https://", 8)) || has_ctrl(url, 0))
    err = "That doesn't look like a direct link. It should start with http:// or https://";
  else if (out[0] != '/' || has_ctrl(out, 1))
    err = "The save path must be a full path on the PS5, like /data/homebrew/game.7z";
  else if (out[strlen(out) - 1] == '/')
    err = "The save path must end with a file name.";
  int n = err ? 0 : list_queue(&q), hi = 0;
  char path[700], other[1024];
  for (int i = 0; i < n && !err; i++) {
    if (q[i].num > hi) hi = q[i].num;
    if (q[i].ext != 0 && q[i].ext != 4) continue; /* only queued or expired */
    job_path(q[i].num, EXTS[q[i].ext], path, sizeof path);
    job_get(path, "out", other, sizeof other);
    if (!strcmp(other, out))
      err = fail("Job %04d already saves to %s. Pick a different file name, or give job %04d a "
                 "fresh link.", q[i].num, out, q[i].num);
  }
  if (!err) {
    sb_t job = {0};
    sb_add(&job, "url=", 4);
    sb_add(&job, url, strlen(url));
    sb_add(&job, "\nout=", 5);
    sb_add(&job, out, strlen(out));
    sb_printf(&job, "\nconnections=%d\n", conns);
    job_path(hi + 1, ".job", path, sizeof path);
    if (!job.p || put_file(path, job.p, job.n))
      err = fail("Couldn't write %s: %s", path, strerror(errno));
    free(job.p);
  }
  if (!err) {
    unlink(p_stop); /* adding a game resumes a paused queue, like the app */
    logmsg("web: added job %04d: %s", hi + 1, out);
    sb_printf(res, ",\"num\":%d", hi + 1);
  }
  free(q);
  free(url);
  return err;
}

/* Finds job `num`; returns its EXTS index or -1. */
static int find_job(int num, char *path, size_t sz) {
  for (int i = 0; i < N_EXTS; i++) {
    job_path(num, EXTS[i], path, sz);
    if (file_exists(path)) return i;
  }
  return -1;
}

static const char *web_relink(const char *body) {
  char *url = malloc(URL_MAX), num_s[16], path[700];
  if (!url) return "out of memory";
  form_get(body, "url", url, URL_MAX);
  form_get(body, "num", num_s, sizeof num_s);
  int num = atoi(num_s), ext = find_job(num, path, sizeof path);
  const char *err = NULL;
  if ((strncasecmp(url, "http://", 7) && strncasecmp(url, "https://", 8)) || has_ctrl(url, 0))
    err = "That doesn't look like a direct link. It should start with http:// or https://";
  else if (ext < 0)
    err = fail("There's no job %04d in the queue.", num);
  else if (ext == 1)
    err = fail("Job %04d is already done.", num);
  /* keep everything but the old link and error */
  sb_t job = {0};
  FILE *f = err ? NULL : fopen(path, "r");
  if (f) {
    char *line = malloc(URL_MAX + 64);
    sb_add(&job, "url=", 4);
    sb_add(&job, url, strlen(url));
    sb_add(&job, "\n", 1);
    while (line && fgets(line, URL_MAX + 64, f))
      if (strncmp(line, "url=", 4) && strncmp(line, "error=", 6)) sb_add(&job, line, strlen(line));
    free(line);
    fclose(f);
    char to[700];
    job_path(num, ".job", to, sizeof to);
    if (!job.p || put_file(to, job.p, job.n))
      err = fail("Couldn't write %s: %s", to, strerror(errno));
    else if (ext != 0)
      unlink(path);
  } else if (!err)
    err = fail("Couldn't read job %04d.", num);
  if (!err) {
    unlink(p_stop); /* like adding a game: carry on */
    logmsg("web: fresh link for job %04d", num);
  }
  free(job.p);
  free(url);
  return err;
}

static const char *web_remove(const char *body) {
  char num_s[16], path[700];
  form_get(body, "num", num_s, sizeof num_s);
  int num = atoi(num_s);
  if (find_job(num, path, sizeof path) < 0) return fail("There's no job %04d in the queue.", num);
  if (busy_job() == num) return "That game is downloading right now. Skip it first, then remove it.";
  unlink(path);
  logmsg("web: removed job %04d", num);
  return NULL;
}

static const char *web_clear(sb_t *res) {
  qent_t *q;
  int n = list_queue(&q), cleared = 0;
  char path[700];
  for (int i = 0; i < n; i++)
    if (q[i].ext >= 1 && q[i].ext <= 3) { /* done, failed, skipped */
      job_path(q[i].num, EXTS[q[i].ext], path, sizeof path);
      if (!unlink(path)) cleared++;
    }
  free(q);
  sb_printf(res, ",\"cleared\":%d", cleared);
  return NULL;
}

static const char *touch(const char *path) {
  int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0666);
  if (fd < 0) return fail("Couldn't write %s: %s", path, strerror(errno));
  close(fd);
  return NULL;
}

static void send_all(int fd, const char *p, size_t len) {
  while (len) {
    ssize_t n = send(fd, p, len, 0);
    if (n <= 0) return;
    p += n;
    len -= (size_t)n;
  }
}

static void web_reply(int fd, int code, const char *type, const char *body, size_t len) {
  char h[256];
  const char *why = code == 200 ? "OK" : code == 400 ? "Bad Request" : code == 403 ? "Forbidden"
                                        : "Not Found";
  int hl = snprintf(h, sizeof h,
                    "HTTP/1.1 %d %s\r\nContent-Type: %s\r\nContent-Length: %zu\r\n"
                    "Cache-Control: no-store\r\nConnection: close\r\n\r\n",
                    code, why, type, len);
  send_all(fd, h, (size_t)hl);
  send_all(fd, body, len);
}

#define WEB_MAX (URL_MAX * 3 + 8192) /* biggest request: a percent-encoded link fits */

static void web_handle(int fd) {
  char *req = malloc(WEB_MAX + 1), *body = NULL;
  size_t n = 0;
  while (req && n < WEB_MAX) {
    ssize_t r = recv(fd, req + n, WEB_MAX - n, 0);
    if (r <= 0) break;
    n += (size_t)r;
    req[n] = 0;
    if ((body = strstr(req, "\r\n\r\n"))) break;
  }
  if (!body) {
    free(req);
    return;
  }
  *body = 0;
  body += 4;
  char *cl = strcasestr(req, "\ncontent-length:");
  long clen = cl ? atol(cl + 16) : 0;
  size_t have = n - (size_t)(body - req), room = WEB_MAX - (size_t)(body - req);
  if (clen < 0 || (size_t)clen > room) {
    const char *e = "{\"error\":\"That request is too large.\"}";
    web_reply(fd, 400, "application/json", e, strlen(e));
    free(req);
    return;
  }
  size_t want = (size_t)clen;
  while (have < want) {
    ssize_t r = recv(fd, body + have, want - have, 0);
    if (r <= 0) break;
    have += (size_t)r;
  }
  if (have < want) { /* cut off: don't act on half a request */
    free(req);
    return;
  }
  body[want] = 0;

  char method[8] = "", path[128] = "";
  sscanf(req, "%7s %127s", method, path);
  char *qs = strchr(path, '?');
  if (qs) *qs = 0;

  sb_t res = {0};
  if (!strcmp(method, "GET") && (!strcmp(path, "/") || !strcmp(path, "/index.html"))) {
    web_reply(fd, 200, "text/html; charset=utf-8", (const char *)ps5dl_webui, ps5dl_webui_len);
  } else if (!strcmp(method, "GET") && !strcmp(path, "/api/state")) {
    web_state(&res);
    web_reply(fd, 200, "application/json", res.p ? res.p : "{}", res.p ? res.n : 2);
  } else if (!strcmp(method, "POST") && !strncmp(path, "/api/", 5)) {
    /* Browsers only send this header from the page itself, so other web
     * sites can't change the queue behind your back. */
    const char *a = path + 5, *err = NULL;
    int forbidden = !strcasestr(req, "\nx-ps5dl:");
    sb_add(&res, "{\"ok\":true", 10);
    if (forbidden)
      err = "Missing X-PS5DL header.";
    else if (!strcmp(a, "add"))
      err = web_add(body, &res);
    else if (!strcmp(a, "relink"))
      err = web_relink(body);
    else if (!strcmp(a, "remove"))
      err = web_remove(body);
    else if (!strcmp(a, "clear"))
      err = web_clear(&res);
    else if (!strcmp(a, "skip"))
      err = busy_job() < 0 ? "Nothing is downloading right now." : touch(p_skip);
    else if (!strcmp(a, "pause"))
      err = touch(p_stop);
    else if (!strcmp(a, "resume"))
      unlink(p_stop);
    else
      err = "Unknown action.";
    if (err) {
      res.n = 0;
      sb_add(&res, "{", 1);
      sb_json(&res, "error", err);
    }
    sb_add(&res, "}", 1);
    web_reply(fd, !err ? 200 : forbidden ? 403 : 400, "application/json", res.p ? res.p : "{}",
              res.p ? res.n : 2);
  } else {
    web_reply(fd, 404, "text/plain", "not found\n", 10);
  }
  free(res.p);
  free(req);
}

/* The address other devices reach the PS5 on (the one with the default route). */
static void local_ip(char *out, size_t sz) {
  snprintf(out, sz, "<PS5 IP>");
  int s = socket(AF_INET, SOCK_DGRAM, 0);
  if (s < 0) return;
  struct sockaddr_in a;
  memset(&a, 0, sizeof a);
  a.sin_family = AF_INET;
  a.sin_port = htons(53);
  inet_pton(AF_INET, "1.1.1.1", &a.sin_addr);
  socklen_t l = sizeof a;
  if (!connect(s, (struct sockaddr *)&a, sizeof a) && !getsockname(s, (struct sockaddr *)&a, &l))
    inet_ntop(AF_INET, &a.sin_addr, out, (socklen_t)sz);
  close(s);
}

static void *web_thread(void *arg) {
  (void)arg;
  int s = socket(AF_INET, SOCK_STREAM, 0), one = 1;
  struct sockaddr_in a;
  memset(&a, 0, sizeof a);
  a.sin_family = AF_INET;
  a.sin_port = htons(WEB_PORT);
  a.sin_addr.s_addr = htonl(INADDR_ANY);
  if (s >= 0) setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (s < 0 || bind(s, (struct sockaddr *)&a, sizeof a) || listen(s, 8)) {
    logmsg("web page unavailable: port %d: %s", WEB_PORT, strerror(errno));
    if (s >= 0) close(s);
    return NULL;
  }
  char ip[64];
  local_ip(ip, sizeof ip);
  logmsg("web page: http://%s:%d", ip, WEB_PORT);
  notify("ps5dl is running.\nOpen http://%s:%d on your phone to add downloads.", ip, WEB_PORT);
  for (;;) {
    int c = accept(s, NULL, NULL);
    if (c < 0) {
      sleep_s(0.2);
      continue;
    }
    struct timeval tv = {5, 0};
    setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    setsockopt(c, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
    web_handle(c);
    close(c);
  }
  return NULL;
}

/* -------------------------------------------------------------- main -- */

int main(int argc, char **argv) {
#ifdef NATIVE
  if (argc > 1) snprintf(g_base, sizeof g_base, "%s", argv[1]);
#else
  (void)argc;
  (void)argv;
#endif
  snprintf(p_status, sizeof p_status, "%s/status.txt", g_base);
  snprintf(p_log, sizeof p_log, "%s/log.txt", g_base);
  snprintf(p_stop, sizeof p_stop, "%s/stop", g_base);
  snprintf(p_skip, sizeof p_skip, "%s/skip", g_base);
  snprintf(p_lock, sizeof p_lock, "%s/lock", g_base);
  snprintf(p_queue, sizeof p_queue, "%s/queue", g_base);
  mkdirs(p_queue);

  int lockfd = open(p_lock, O_RDWR | O_CREAT, 0666);
  if (lockfd < 0 || flock(lockfd, LOCK_EX | LOCK_NB)) {
    printf("ps5dl is already running\n");
    return 1;
  }
  unlink(p_stop);
  unlink(p_skip);
  {
    struct stat st;
    if (stat(p_log, &st) == 0 && st.st_size > 512 * 1024) {
      FILE *lf = fopen(p_log, "w");
      if (lf) fclose(lf);
    }
  }
  signal(SIGPIPE, SIG_IGN); /* a closed connection is an error, not the end */
  logmsg("ps5dl " VERSION " starting");

  /* an old-style single job.txt becomes a queue entry */
  {
    char old[700];
    snprintf(old, sizeof old, "%s/job.txt", g_base);
    int unfinished = 0;
    if (file_exists(old)) {
      /* only carry it over if that download never finished */
      FILE *jf = fopen(old, "r");
      char line[1200];
      while (jf && fgets(line, sizeof line, jf)) {
        trim(line);
        if (!strncmp(line, "out=", 4)) {
          char st[1300];
          snprintf(st, sizeof st, "%s.ps5dl", line + 4);
          unfinished = file_exists(st);
        }
      }
      if (jf) fclose(jf);
      if (!unfinished) unlink(old);
    }
    if (unfinished && file_exists(old)) {
      int hi = -1;
      const char *exts[] = {".job", ".done", ".failed", ".skipped", ".expired"};
      DIR *d = opendir(p_queue);
      if (d) {
        struct dirent *e;
        while ((e = readdir(d)))
          for (int i = 0; i < 5; i++) {
            int n = job_num(e->d_name, exts[i]);
            if (n > hi) hi = n;
          }
        closedir(d);
      }
      char to[700];
      job_path(hi + 1, ".job", to, sizeof to);
      rename(old, to);
    }
  }

  psa_crypto_init();
  mbedtls_x509_crt_init(&g_ca);
  int perr = mbedtls_x509_crt_parse(&g_ca, ps5dl_cacert, ps5dl_cacert_len);
  if (perr < 0) logmsg("warning: CA bundle parse error %d", perr);

  pthread_t st, web;
  pthread_create(&st, NULL, status_thread, NULL);
  pthread_create(&web, NULL, web_thread, NULL);

  /* Runs until the PS5 restarts: works through the queue, then waits for more. */
  int done = 0, failed = 0, skipped = 0, expired = 0, paused = 0, idle_expired = -1;
  for (;;) {
    if (file_exists(p_stop)) {
      if (!paused) {
        paused = 1;
        g_jobid[0] = 0;
        g_out[0] = 0;
        G.done = G.total = 0;
        status_msg("stopped", "paused; resume to continue");
      }
      sleep_s(1);
      continue;
    }
    if (paused) {
      paused = 0;
      logmsg("resuming");
      status_msg("idle", "");
    }
    int num = -1;
    scan_queue(".job", -1, &num);
    if (num < 0) {
      unlink(p_skip); /* nothing to skip */
      g_jobid[0] = 0;
      g_out[0] = 0;
      G.done = G.total = 0;
      g_pending = 0;
      int still_expired = scan_queue(".expired", -1, NULL);
      if (done + failed + skipped + expired) {
        status_msg("finished", "queue finished: %d done, %d failed, %d skipped%s", done, failed,
                   skipped,
                   still_expired ? ", some waiting for a fresh link (relink them)" : "");
        logmsg("queue finished: %d done, %d failed, %d skipped, %d moved aside (expired), %d "
               "still waiting for a link", done, failed, skipped, expired, still_expired);
        if (still_expired)
          notify("ps5dl: queue finished. %d game(s) still need a fresh link.", still_expired);
        else
          notify("ps5dl: queue finished (%d done)", done);
        done = failed = skipped = expired = 0;
      } else if (strcmp(g_state, "finished") &&
                 (strcmp(g_state, "idle") || still_expired != idle_expired)) {
        status_msg("idle", "%s",
                   still_expired ? "some games are waiting for a fresh link (relink them)" : "");
      }
      idle_expired = still_expired;
      sleep_s(1);
      continue;
    }
    int r = run_job(num);
    if (r == R_DONE) {
      job_move(num, ".done");
      done++;
    } else if (r == R_FAILED) {
      FILE *jf = fopen(p_job, "a");
      if (jf) {
        fprintf(jf, "error=%s\n", G.msg);
        fclose(jf);
      }
      job_move(num, ".failed");
      failed++;
    } else if (r == R_SKIPPED) {
      job_move(num, ".skipped");
      skipped++;
    } else if (r == R_EXPIRED) {
      job_move(num, ".expired");
      expired++;
    } else {
      logmsg("paused by request");
      notify("ps5dl: paused. Progress is kept.");
    }
  }
}
