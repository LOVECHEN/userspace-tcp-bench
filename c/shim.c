#include "lwip/init.h"
#include "lwip/netif.h"
#include "lwip/tcp.h"
#include "lwip/timeouts.h"
#include <string.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

enum { SINK = 1, SOURCE = 2, ECHO = 3, IDLE = 4 };
static struct netif nif;
static int tun, mtu;
static char junk[65536], zero[65536];

u32_t sys_now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (u32_t)(t.tv_sec * 1000 + t.tv_nsec / 1000000);
}
static err_t out(struct netif *n, struct pbuf *p, const ip4_addr_t *to) {
  struct iovec v[64];
  int k = 0;
  for (; p && k < 64; p = p->next) v[k++] = (struct iovec){p->payload, p->len};
  (void)!writev(tun, v, k);
  return ERR_OK;
}
static err_t up(struct netif *n) { n->mtu = mtu; n->output = out; n->flags |= NETIF_FLAG_UP | NETIF_FLAG_LINK_UP; return ERR_OK; }

static void fill(struct tcp_pcb *c) {
  while (tcp_sndbuf(c) > 0) {
    u32_t n = tcp_sndbuf(c);
    if (n > 65535) n = 65535;
    if (tcp_write(c, zero, n, TCP_WRITE_FLAG_COPY) != ERR_OK) break;
  }
  tcp_output(c);
}
static err_t sent(void *a, struct tcp_pcb *c, u16_t n) { if (tcp_sndbuf(c) >= 65535) fill(c); return ERR_OK; }
static void failed(void *a, err_t e) {}
static err_t got(void *a, struct tcp_pcb *c, struct pbuf *p, err_t e) {
  if (!p) {
    tcp_recv(c, NULL); tcp_sent(c, NULL);
    if (tcp_close(c) != ERR_OK) { tcp_abort(c); return ERR_ABRT; }
    return ERR_OK;
  }
  u32_t left = p->tot_len;
  for (struct pbuf *q = p; q; q = q->next) {
    memcpy(junk, q->payload, q->len);
    if ((long)a == ECHO) tcp_write(c, junk, q->len, TCP_WRITE_FLAG_COPY);
  }
  while (left) { u16_t n = left > 65535 ? 65535 : left; tcp_recved(c, n); left -= n; }
  pbuf_free(p);
  if ((long)a == ECHO) tcp_output(c);
  return ERR_OK;
}
static err_t came(void *a, struct tcp_pcb *c, err_t e) {
  if (e != ERR_OK || !c) return ERR_VAL;
  tcp_arg(c, a); tcp_recv(c, got); tcp_err(c, failed); tcp_nagle_disable(c);
  if ((long)a == SOURCE) { tcp_sent(c, sent); fill(c); }
  return ERR_OK;
}
void lw_start(int fd, int m) {
  ip4_addr_t ip, mask, gw;
  tun = fd; mtu = m;
  lwip_init();
  IP4_ADDR(&ip, 10, 9, 0, 2); IP4_ADDR(&mask, 255, 255, 255, 0); IP4_ADDR(&gw, 10, 9, 0, 1);
  netif_add(&nif, &ip, &mask, &gw, NULL, up, ip_input);
  netif_set_default(&nif); netif_set_up(&nif);
  for (long k = SINK; k <= IDLE; k++) {
    struct tcp_pcb *l = tcp_new();
    tcp_bind(l, IP_ADDR_ANY, 5000 + k);
    l = tcp_listen_with_backlog(l, 255);
    tcp_arg(l, (void *)k); tcp_accept(l, came);
  }
}
/* returns frames read */
int lw_read(void) {
  int n = 0;
  for (; n < 64; n++) {
    struct pbuf *p = pbuf_alloc(PBUF_RAW, mtu, PBUF_RAM);
    ssize_t r = read(tun, p->payload, mtu);
    if (r <= 0) { pbuf_free(p); break; }
    p->len = p->tot_len = r;
    if (nif.input(p, &nif) != ERR_OK) pbuf_free(p);
  }
  return n;
}
int lw_wait(void) { sys_check_timeouts(); u32_t t = sys_timeouts_sleeptime(); return t > 1000 ? 1000 : (int)t; }
