#!/bin/sh
# Alternative PID 1 for the microVM (init=/opt/mf/diag): runs diag.py inside
# the nested guest, which prints its result to the console, then powers off.
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev 2>/dev/null
/usr/bin/python3 /opt/mf/diag.py /opt/mf/dataset.bin "microvm guest (nested)"
echo o >/proc/sysrq-trigger
