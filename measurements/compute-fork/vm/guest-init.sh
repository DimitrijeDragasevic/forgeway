#!/bin/sh
# PID 1 of the microVM: bring up the network with the fixed address every
# copy shares, then become the service (build chosen by mf.build= on the
# kernel command line).
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev 2>/dev/null
ip link set lo up
ip addr add 172.16.0.2/30 dev eth0
ip link set eth0 up
ip route add default via 172.16.0.1
export DATA_PATH=/opt/mf/dataset.bin PORT=8080
case " $(cat /proc/cmdline) " in
  *" mf.build=python "*) exec /usr/bin/python3 /opt/mf/svc.py ;;
  *) exec /opt/mf/svc-go ;;
esac
