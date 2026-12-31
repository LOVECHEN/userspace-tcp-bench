# userspace-tcp-bench

Compares smoltcp and lwIP when they terminate TCP in user space behind a TUN device, with the Linux kernel as the peer. One stack thread, one read or write per frame, 1 MB windows, both compute checksums in software and copy application data in and out.

Only compare rows of the same run: shared CI machines differ from run to run. Results are in the summary of each workflow run.
