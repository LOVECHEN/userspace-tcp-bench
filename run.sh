#!/bin/sh
# needs root for the TUN device
ulimit -n 65536
B=target/release/userspace-tcp-bench
echo "| stack | MTU | idle | download Gbit/s (per CPU s) | upload (per CPU s) | 100 downloads (per CPU s) | round trips/s | new connections/s | CPU at rest |"
echo "|---|---|---|---|---|---|---|---|---|"
for r in 1 2; do for m in 1500 65000; do for i in 0 200 1000 5000; do for s in smoltcp smoltcp-split lwip; do
  timeout 90 $B $s $m $i || echo "| $s | $m | $i | failed |"
  sleep 1
done; done; done; done
