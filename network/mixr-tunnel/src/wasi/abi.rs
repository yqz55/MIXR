//! Stable ABI contract between the EasyTier WASI guest and its runtime.
//!
//! A runtime must provide every function in the `mixr_host` import module
//! and call the guest lifecycle exports listed in [`GUEST_EXPORTS`]. The raw
//! import declarations live in the target-only `imports` Module.
//! Rust visibility does not define this cross-language contract; the imported
//! and exported WebAssembly symbol names and signatures do.
//!
//! Every `u32` pointer is an offset in wasm32 guest linear memory, never a
//! native host pointer. The runtime must copy input bytes before an import
//! returns and may write result bytes only during the matching `take_*` call.
//! An operation ID belongs to core until a terminal `take_*` call consumes it
//! or the runtime receives the `cancel_operation` import.

/// WebAssembly import module a WASI runtime must implement.
pub const HOST_IMPORT_MODULE: &str = "mixr_host";

/// AEAD algorithm identifiers accepted by the optional crypto imports.
pub const AEAD_AES_128_GCM: u32 = 1;
pub const AEAD_AES_256_GCM: u32 = 2;
pub const AEAD_CHACHA20_POLY1305: u32 = 3;

/// The Host could not authenticate an AEAD record.
///
/// Unlike other non-zero crypto statuses, this must not fall back to the
/// built-in implementation because an in-place open may have changed bytes.
pub const HOST_CRYPTO_AUTH_FAILED: i32 = -10;

/// Version of the JSON document accepted by `mixr_instance_create`.
pub const CORE_INSTANCE_CONFIG_VERSION: u32 = 14;

/// Version of the JSON document accepted by `mixr_web_client_create`.
#[cfg(feature = "management")]
pub const WEB_CLIENT_CONFIG_VERSION: u32 = 1;

/// Version of the public data-plane guest export contract.
pub const DATA_PLANE_ABI_VERSION: u32 = 4;

/// Version of the protobuf RPC guest export contract.
#[cfg(feature = "management-rpc")]
pub const RPC_ABI_VERSION: u32 = 2;

/// `mixr_rpc_response_take` has not completed yet.
#[cfg(feature = "management-rpc")]
pub const RPC_STATUS_PENDING: i32 = -6;

/// The guest exposes an instance-scoped data-plane operation broker.
pub const DATA_PLANE_CAPABILITY: u64 = 1 << 0;
/// The guest data plane supports TCP streams and listeners.
pub const DATA_PLANE_TCP_CAPABILITY: u64 = 1 << 1;
/// The guest data plane supports UDP sockets.
pub const DATA_PLANE_UDP_CAPABILITY: u64 = 1 << 2;
/// Update the read deadline in `mixr_data_plane_resource_deadline_set`.
pub const DATA_PLANE_DEADLINE_READ: u32 = 1 << 0;
/// Update the write deadline in `mixr_data_plane_resource_deadline_set`.
pub const DATA_PLANE_DEADLINE_WRITE: u32 = 1 << 1;
/// Version of the host tunnel metadata and export contract.
pub const HOST_TUNNEL_ABI_VERSION: u32 = 1;

/// Guest exports a WASI runtime calls to manage a core instance.
///
/// Buffer allocation precedes config, packet, and error-copy calls. Instance
/// creation and lifecycle use the returned instance handle. A runtime drives
/// all asynchronous guest work through `mixr_instance_drive` and host
/// completion notifications.
pub const GUEST_EXPORTS: &[&str] = &[
    // WASI command initialization. This only binds the runtime; core lifecycle
    // still starts through the instance exports below.
    "_start",
    // Module-wide logging; no instance handle is required. Levels 0..=5 are
    // off, error, warn, info, debug, trace (matching api.logger.LogLevel).
    // set_level(u32) -> i32 returns 0, or -3 without changing the level for
    // invalid input. level() -> u32 defaults to info. _start is idempotent
    // and does not reset the level. Output uses the WASI stdout sink.
    "mixr_logger_set_level",
    "mixr_logger_level",
    // Guest-memory buffers.
    "mixr_buffer_alloc",
    "mixr_buffer_free",
    // Instance lifecycle and external runtime driving.
    "mixr_instance_create",
    "mixr_instance_start",
    "mixr_instance_stop",
    "mixr_instance_drive",
    "mixr_instance_notify_completions",
    "mixr_instance_state",
    "mixr_instance_next_deadline_millis",
    // Raw IP packet ingress and error retrieval.
    "mixr_instance_send_packet",
    "mixr_instance_drop",
    "mixr_instance_error_len",
    "mixr_instance_error_copy",
];

/// Guest exports present when process-level WebClient management is enabled.
#[cfg(feature = "management")]
pub const WEB_CLIENT_GUEST_EXPORTS: &[&str] = &[
    "mixr_web_client_create",
    "mixr_web_client_drive",
    "mixr_web_client_notify_completions",
    "mixr_web_client_next_deadline_millis",
    "mixr_web_client_is_connected",
    "mixr_web_client_drop",
];

/// Guest exports present when protobuf management RPC is enabled.
///
/// `mixr_rpc_request_submit` accepts a serialized
/// `common.DirectRpcRequest`. Its `full_method_name` uses the canonical
/// protobuf reflection name, and `request` contains the serialized protobuf
/// input. An absent `timeout_ms` means the dispatcher has no timeout.
/// `mixr_rpc_response_take` returns a serialized `common.RpcResponse`,
/// including any method error.
/// Submit writes an opaque big-endian `u64` operation ID. A response take
/// returns [`RPC_STATUS_PENDING`] while running; `(output, capacity) == (0,
/// 0)` probes the size, and an undersized buffer returns the required size
/// without consuming the response. Free cancels pending work and discards
/// any retained result.
#[cfg(feature = "management-rpc")]
pub const RPC_GUEST_EXPORTS: &[&str] = &[
    "mixr_rpc_abi_version",
    "mixr_rpc_request_submit",
    "mixr_rpc_response_take",
    "mixr_rpc_operation_free",
];

/// Guest exports present with the host tunnel feature.
#[cfg(feature = "wasm-host-tunnel")]
pub const HOST_TUNNEL_GUEST_EXPORTS: &[&str] = &[
    "mixr_host_tunnel_abi_version",
    "mixr_instance_accept_tunnel",
];

/// Guest exports present when the core is built with the smoltcp data plane.
#[cfg(feature = "proxy-smoltcp-stack")]
pub const DATA_PLANE_GUEST_EXPORTS: &[&str] = &[
    // ABI discovery.
    "mixr_data_plane_abi_version",
    "mixr_data_plane_capabilities",
    // Data-plane operation submission.
    "mixr_data_plane_tcp_connect_submit",
    "mixr_data_plane_tcp_bind_submit",
    "mixr_data_plane_tcp_accept_submit",
    "mixr_data_plane_tcp_read_submit",
    "mixr_data_plane_tcp_write_submit",
    "mixr_data_plane_tcp_shutdown_write_submit",
    "mixr_data_plane_udp_bind_submit",
    "mixr_data_plane_udp_receive_submit",
    "mixr_data_plane_udp_send_submit",
    "mixr_data_plane_resource_deadline_set",
    // Completion, result, and resource lifecycle.
    "mixr_data_plane_completion_drain",
    "mixr_data_plane_result_size",
    "mixr_data_plane_tcp_connect_result_take",
    "mixr_data_plane_tcp_bind_result_take",
    "mixr_data_plane_tcp_accept_result_take",
    "mixr_data_plane_tcp_read_result_take",
    "mixr_data_plane_tcp_write_result_take",
    "mixr_data_plane_tcp_shutdown_write_result_take",
    "mixr_data_plane_udp_bind_result_take",
    "mixr_data_plane_udp_receive_result_take",
    "mixr_data_plane_udp_send_result_take",
    "mixr_data_plane_operation_cancel",
    "mixr_data_plane_operation_free",
    "mixr_data_plane_resource_close",
];
