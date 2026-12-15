# MXL Fabrics: cross-host media transfer

**Status:** Proposed validation plan. ARM64 compatibility and hardware RDMA performance have not yet been verified for this project.

MXL (Media eXchange Layer) supports cross-host media transfers through **MXL Fabrics**. It uses libfabric to provide a common interface for shared memory, TCP, RDMA Verbs and AWS Elastic Fabric Adapter (EFA).

Develop and test locally over TCP, then validate hardware RDMA on two EFA-enabled EC2 instances in Sydney. **MXL requires remote writes**, so a successful TCP connection or RDMA read alone is insufficient.

## 1. Verify ARM64 compatibility and test locally

1. Verify that MXL, libfabric and the replay components needed for the test build and run on Linux ARM64 before provisioning the EC2 pair.
2. Enable the OFI backend by adding `-DMXL_ENABLE_FABRICS_OFI=ON` to the MXL CMake configuration.
3. Use `mxl-fabrics-info` to inspect available providers and capabilities.
4. Run `mxl-fabrics-demo` over TCP between local processes. Confirm media transfer and record the configuration as a baseline for the EFA test.

## 2. Validate hardware RDMA on AWS

| Setting | Proposed configuration |
|---|---|
| Region | `ap-southeast-2` (Sydney) |
| Instances | 2 × `c8gd.24xlarge` |
| CPU per instance | 96 ARM64 vCPUs |
| Memory per instance | 192 GiB |
| Networking per instance | 40 Gbps |
| Required EFA capabilities | Hardware RDMA read and write |
| Network placement | Same VPC and Availability Zone, preferably in a cluster placement group |

Automate provisioning and teardown together. Before launch, confirm instance availability in the selected zone and verify hardware RDMA write support for the instance type.

- **Provision:** Enable EFA on both hosts, install compatible EFA drivers and libfabric, and configure security groups to allow EFA traffic between the hosts in both directions.
- **Verify:** Run `mxl-fabrics-info` on both hosts. Confirm that the EFA provider exposes remote writes, then run `mxl-fabrics-demo` across the two hosts. Verify that the transfer uses hardware RDMA writes rather than TCP fallback or emulated writes.
- **Measure:** Record the software versions, provider configuration, transfer latency and sustained throughput. Compare with the TCP baseline and the replay project's 1080p50 payload rate of 2.074 Gbps per flow.
- **Tear down:** Save results, terminate both instances and remove test-only resources, including after failed runs.

## Estimated compute cost

| Purchasing model | Combined cost for both instances |
|---|---:|
| On-Demand | US$12.35/hour |
| Spot | Approximately US$2.48/hour |

These are planning estimates for compute only. Check current Sydney pricing and Spot capacity before provisioning.

## What this test can establish

EFA is suitable for developing distributed DMF applications and measuring MXL performance on AWS. It does not reproduce the behaviour of a physical RoCEv2 network. Validate that separately on representative RoCEv2 hardware.

**Reference:** [MXL Fabrics Getting Started](https://dmf-mxl.github.io/mxl/latest/FabricsGettingStarted/)
