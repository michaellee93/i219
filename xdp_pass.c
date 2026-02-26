// clang-format off
// linux/bpf.h must come first: bpf_helpers.h needs the __u32/__u64 types it defines
#include <linux/bpf.h>
#include <bpf/bpf_helpers.h>
// clang-format on

SEC("xdp")
int xdp_pass(struct xdp_md *ctx) { return XDP_PASS; }

char LICENSE[] SEC("license") = "GPL";
