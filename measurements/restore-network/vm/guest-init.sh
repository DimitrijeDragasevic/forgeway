#!/bin/sh
# PID 1 of the microVM: bring up the network with the fixed address every
# copy shares, then become the service. mf.mode= on the kernel command line
# says what the service holds a database connection to:
#   plain  none
#   dbext  the stand-in database outside the microVM, on the namespace's side
#          of tap0 (172.16.0.1)
#   dbin   a stand-in database started here, inside the microVM, so that a
#          snapshot takes the database and both ends of the connection
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev 2>/dev/null
ip link set lo up
ip addr add 172.16.0.2/30 dev eth0
ip link set eth0 up
ip route add default via 172.16.0.1
case " $(cat /proc/cmdline) " in
  *" mf.mode=dbext "*) exec /opt/mf/svc -db 172.16.0.1:15432 ;;
  *" mf.mode=dbin "*)
    /opt/mf/mfdb -listen 127.0.0.1:15432 -instance guest &
    exec /opt/mf/svc -db 127.0.0.1:15432 ;;
  *) exec /opt/mf/svc ;;
esac
