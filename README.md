# i219

A userspace driver for the Intel I219-V, written in Rust on top of VFIO.

This is not a general driver. I highly advise against using it for anything. It was built for one purpose, to find out how fast a consumer chipset NIC can turn around a UDP packet after bypassing the kernel.

It's the code behind a six-part blog series, [Kernel Bypass](https://underclock.ing/series/kernel-bypass/). Each branch is the finished state of one post.

| Branch  | Post                                                                                    | What it adds                                                                                                  |
| ------- | --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `part1` | [Tuning the kernel](https://underclock.ing/kernel-bypass-1/)                            | Kernel-driver baseline: UDP receiver with hardware timestamps, plus the T420 sender that measures round trips |
| `part2` | [Taking the device from the kernel](https://underclock.ing/kernel-bypass-2/)            | VFIO container/group/device, BAR0 mapping, DMA buffer, PHY access over MDIO (blinks the LEDs)                 |
| `part3` | [DMA and RX Queues](https://underclock.ing/kernel-bypass-3/)                            | Link bring-up, RX descriptor ring, busy-polled receive                                                        |
| `part4` | [Transmit Protocol](https://underclock.ing/kernel-bypass-4/)                            | TX ring, Ethernet/IPv4/UDP parsing and encoding, bird-sighting replies                                        |
| `part5` | [Measuring our packets](https://underclock.ing/kernel-bypass-5/)                        | RX/TX hardware timestamps, MMIO cost benchmark, guarded SYSTIM reads                                          |

`main` follows the latest part.

## Results

Round trip measured by the sender's NIC, 130k replies, receiver timestamps off:

|                        | min     | median  | p99.9   |
| ---------------------- | ------- | ------- | ------- |
| e1000e (kernel), tuned | 31.9 µs | 39.3 µs | 52.6 µs |
| this driver            | 8.3 µs  | 19.1 µs | 31.6 µs |

The remaining latency is dominated by a ~25 µs transmit cycle inside the NIC that I wasn't able to get around. [Part 6](https://underclock.ing/kernel-bypass-6/) covers the attempts.
