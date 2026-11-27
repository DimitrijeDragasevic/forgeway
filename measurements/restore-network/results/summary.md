# restore-network summary

Timings in ms, median [min-max] (n). Every window starts just before the restore command and ends at the first 200 from GET /state.

## Restores with their network

| part | series cold | series pool | single cold | single pool |
|---|---|---|---|---|
| restore command start to first answer | 274.31 [215.98-347.74] (50) | 253.25 [183.70-403.06] (50) | 273.36 [253.27-300.26] (5) | 224.51 [219.55-272.72] (5) |
| network: setup steps (cold) or claim (pool) | 24.79 [18.96-34.88] (50) | 0.01 [0.01-0.05] (50) | 22.31 [20.42-25.80] (5) | 0.01 [0.01-0.02] (5) |
| command start to Firecracker start | 25.71 [19.97-36.29] (50) | 0.95 [0.79-1.42] (50) | 23.15 [21.36-26.63] (5) | 0.99 [0.83-1.05] (5) |
| Firecracker start to API socket | 1.62 [0.76-3.97] (50) | 1.59 [1.34-2.09] (50) | 1.35 [0.71-1.95] (5) | 1.54 [1.52-1.58] (5) |
| snapshot load (PUT /snapshot/load, resumed) | 4.33 [2.96-9.38] (50) | 3.93 [2.77-6.69] (50) | 4.49 [2.74-7.16] (5) | 3.44 [3.10-4.52] (5) |
| snapshot loaded to first answer | 241.44 [189.44-317.42] (50) | 246.54 [178.01-395.58] (50) | 241.30 [221.54-272.89] (5) | 218.43 [213.75-265.68] (5) |
| first copy total ms | 294.00 [256.40-347.09] (5) | 264.80 [244.51-403.06] (5) | - | - |
| last copy total ms | 284.62 [253.88-322.42] (5) | 265.03 [237.55-273.31] (5) | - | - |
| failed copies (no answer; answered when asked again) | 0 (0) | 0 (0) | 0 (0) | 0 (0) |

Pool entry setup, done before the window: 20.07 [15.53-28.30] (55). Teardown, outside every window: 13.28 [7.78-21.65] (129).

### Cold setup steps

| step | ms |
|---|---|
| netns_add | 2.42 [1.21-4.82] (55) |
| lo_up | 1.32 [0.94-2.69] (55) |
| tap_add | 1.39 [0.91-2.73] (55) |
| tap_mac | 1.17 [0.82-2.04] (55) |
| tap_addr | 1.15 [0.81-1.96] (55) |
| tap_up | 1.12 [0.81-1.94] (55) |
| neigh_pin | 1.08 [0.72-1.81] (55) |
| veth_add | 2.09 [1.20-9.18] (55) |
| veth_host_addr | 1.60 [0.62-7.30] (55) |
| veth_host_up | 1.35 [0.69-8.02] (55) |
| veth_ns_addr | 1.41 [0.80-6.21] (55) |
| veth_ns_up | 1.51 [0.82-6.28] (55) |
| ip_forward | 1.64 [1.05-7.85] (55) |
| dnat | 1.73 [1.26-4.61] (55) |

## Held database connection

| case variant | outcomes | restore total | call |
|---|---|---|---|
| dbext retry | remedy_ok x5 | 211.18 [193.33-271.36] (5) | 35.28 [31.33-56.37] (5) |
| dbext stale | reset x5 | 269.08 [203.76-336.37] (5) | 6.43 [5.31-9.70] (5) |
| dbin cosnap | ok x5 | 207.49 [207.35-293.01] (5) | 39.17 [24.87-77.33] (5) |

Two dbin copies alive at once: each copy counted from the snapshot.

## MPTCP under CRIU

| variant | listener protocol | outcomes | dump | notes |
|---|---|---|---|---|
| default | 262 x5 | dump_failed x5 | 7.96 [7.38-21.12] (5) | - |
| off | 6 x5 | works x5 | 10.96 [10.09-12.62] (5) | - |
- default dump error: `(00.001423) 	type ext4 source /dev/vda1 mnt_id 50 s_dev 0xfd00001 / @ ./ flags 0x300000 options discard,errors=remount-ro,commit=30`
- default dump error: `(00.001515) 	type vfat source /dev/vda15 mnt_id 57 s_dev 0xfd0000f / @ ./boot/efi flags 0x300000 options fmask=0077,dmask=0077,codepage=437,iocharset=iso8859-1,shortname=mixed,errors=remount-ro`
- default dump error: `(00.004143) Error (criu/sk-inet.c:137): inet: Unsupported proto 262 for socket 15d99`
- default dump error: `(00.001128) 	type ext4 source /dev/vda1 mnt_id 50 s_dev 0xfd00001 / @ ./ flags 0x300000 options discard,errors=remount-ro,commit=30`
- default dump error: `(00.001198) 	type vfat source /dev/vda15 mnt_id 57 s_dev 0xfd0000f / @ ./boot/efi flags 0x300000 options fmask=0077,dmask=0077,codepage=437,iocharset=iso8859-1,shortname=mixed,errors=remount-ro`
- off dump error: `(00.001418) 	type ext4 source /dev/vda1 mnt_id 50 s_dev 0xfd00001 / @ ./ flags 0x300000 options discard,errors=remount-ro,commit=30`
- off dump error: `(00.001493) 	type vfat source /dev/vda15 mnt_id 57 s_dev 0xfd0000f / @ ./boot/efi flags 0x300000 options fmask=0077,dmask=0077,codepage=437,iocharset=iso8859-1,shortname=mixed,errors=remount-ro`
- off dump error: `(00.001402) 	type ext4 source /dev/vda1 mnt_id 50 s_dev 0xfd00001 / @ ./ flags 0x300000 options discard,errors=remount-ro,commit=30`
- off dump error: `(00.001475) 	type vfat source /dev/vda15 mnt_id 57 s_dev 0xfd0000f / @ ./boot/efi flags 0x300000 options fmask=0077,dmask=0077,codepage=437,iocharset=iso8859-1,shortname=mixed,errors=remount-ro`
- off dump error: `(00.001190) 	type ext4 source /dev/vda1 mnt_id 50 s_dev 0xfd00001 / @ ./ flags 0x300000 options discard,errors=remount-ro,commit=30`

## Checks

Failed checks: 0. Missing readings: 0. Failed copies: 0. Lost pins: 0.

