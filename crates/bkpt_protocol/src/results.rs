// SPDX-License-Identifier: GPL-3.0-or-later
//! Public result contracts. GDB MI strings stay strings; provider-specific
//! extension fields are allowed, while the fields consumed by clients are typed.
use crate::{operations::GroupAction, CloseState, Error, ProbeKind, Scope};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf};

macro_rules! records {
    ($($(#[$meta:meta])* $name:ident { $($(#[$field_meta:meta])* $field:ident: $ty:ty),* $(,)? })*) => {$ (
        $(#[$meta])*
        #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
        pub struct $name { $($(#[$field_meta])* pub $field: $ty),* }
    )*};
}

records! {
    SystemRegister { group: String, name: String, address: u32, value: u32 }
    SystemRegisters {
        profile: String, core: String, security: bool, fpu: bool,
        #[schemars(length(min = 1, max = 64))]
        registers: Vec<SystemRegister>
    }
    SecurityBank {
        available: bool, reason: Option<String>, msp: Option<String>, psp: Option<String>,
        control: Option<String>, faultmask: Option<String>, basepri: Option<String>,
        primask: Option<String>, msplim: Option<String>, psplim: Option<String>
    }
    SecurityBanks { secure: SecurityBank, nonsecure: SecurityBank }
    /// A fresh halted observation. Enabled remains unknown without device evidence.
    Security {
        schema: u32, implemented: bool, enabled: SecurityEnabled,
        state: SecurityState, secure_debug: SecureDebug,
        dscsr: Option<String>, banks: Option<SecurityBanks>
    }
    SourceLocation { file: Option<String>, line: Option<String> }
    /// Optional interpretation of the debugger's source/function fields. Never a frame identity.
    FramePresentation {
        language: String, display_name: String, classification: String, provenance: String
    }
    /// Optional evidence for displaying a variable. A missing value in a simple MI
    /// listing can be an aggregate; only explicit debugger evidence proves optimization.
    VariablePresentation {
        role: String, availability: String, provenance: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] display_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] type_provenance: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] display_value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] expandable: Option<bool>
    }
    WatchpointStop {
        access: String, number: Option<String>, expression: Option<String>,
        old_value: Option<String>, new_value: Option<String>, value: Option<String>
    }
    Stop {
        #[serde(default, skip_serializing_if = "Option::is_none")] presentation: Option<FramePresentation>,
        #[serde(default, skip_serializing_if="Option::is_none")] level: Option<String>,
        reason: String, pc: Option<String>, function: Option<String>, source: SourceLocation,
        signal: Option<String>, breakpoint: Option<String>, watchpoint: Option<WatchpointStop>, image_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] breakpoint_location: Option<String>,
        /// The debugger's own word for this stop (`breakpoint-hit`, `end-stepping-range`,
        /// `function-finished`, `signal-received`, ...). `reason` groups these for policy;
        /// this one is for display. Absent on stops the engine reads back itself.
        native_reason: Option<String>,
        /// True when the debugger says `breakpoint` was temporary and is already deleted:
        /// the destination of `run.to` or of a launch `run_to`, not a listed breakpoint.
        #[serde(default, skip_serializing_if = "Option::is_none")] temporary: Option<bool>
    }
    CoreState {
        core_id: String, state: String, state_revision: u64, stop_id: u64,
        /// Verified attach identity, included in session status; absent in early core events.
        #[serde(default, skip_serializing_if = "Option::is_none")] cpuid: Option<u32>,
        stopped: Option<Stop>,
        /// Null for a core that is only watched and has no ELF.
        elf: Option<PathBuf>, source_revision: u64,
        image_set: crate::images::ImageSet, image_identities: BTreeMap<String, String>, symbols_loaded: bool
    }
    SessionProbe {
        kind: ProbeKind,
        /// Empty when the probe has none.
        serial: String,
        /// What the probe has said about itself. Only with the new probe host.
        #[serde(default, skip_serializing_if = "Option::is_none")] location: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] interface: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")] product: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] firmware: Option<String>
    }
    /// Present for simulator sessions: which simulator runs the target.
    SessionSimulator { provider: String, executable: PathBuf, mcu: String }
    /// Null means the native server did not report a reset capability decision.
    SessionCapabilities {
        target_reset: Option<bool>, target_reset_reason: String, after: Vec<CloseState>,
        report: crate::capabilities::CapabilityReport
    }
    SessionStatus {
        /// The target.scan result observed at open. Effects cover inventory reads only.
        // The schema directory already exports the full target.scan schema.
        // Inlining it again in every status and recovery reply exceeds the wire limit.
        #[schemars(with = "Option<BTreeMap<String, Value>>")]
        #[serde(default, skip_serializing_if = "Option::is_none")] discovery: Option<Box<crate::discovery::ScanResult>>,
        #[serde(default, skip_serializing_if = "Option::is_none")] discovery_error: Option<String>,
        session_id: String, state: String, #[serde(default)] arch: crate::Arch, probe: SessionProbe, cores: Vec<CoreState>,
        #[serde(default, skip_serializing_if = "Option::is_none")] recording: Option<SessionRecordingStatus>,
        launch: LaunchStatus, capabilities: SessionCapabilities,
        #[serde(default, skip_serializing_if = "Option::is_none")] simulator: Option<SessionSimulator>,
        #[serde(default, skip_serializing_if = "Option::is_none")] streaming: Option<StreamingStatus>,
        /// Per-request outcomes installed at the attach halt, before launch.
        /// Older engines and ordinary status replies may omit these receipts.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] breakpoints: BTreeMap<String, Vec<PresetBreakpoint>>
    }
    SessionRecordingStatus { directory: PathBuf, database: PathBuf, format: String,
        #[serde(default)] instruction_trace: bool }
    PresetBreakpoint {
        location: String, image_id: Option<String>, breakpoint: Option<DebugPoint>, error: Option<Error>
    }
    FirmwareImage { image_id: String, elf: PathBuf, verification: FirmwareVerification }
    FirmwareVerification { matched: bool, method: String, full_image: bool, bytes: u64, chunks: u64, images: Option<Vec<FirmwareImage>> }
    CoreVerification { core_id: String, verification: FirmwareVerification }
    NativeLaunchCore { id: String, state: String, error: String }
    NativeLaunch {
        schema: u32, token: String, sequence: u64, issued: bool,
        error: String, cores: Vec<NativeLaunchCore>
    }
    /// Launch failure can precede reset issuance or follow an uncertain write.
    LaunchStatus {
        state: String, generation: Option<u64>, issued: Option<ResetIssued>,
        sequence: Option<u64>, native: Option<NativeLaunch>,
        firmware: Option<Vec<CoreVerification>>, applied_cores: Option<Vec<String>>,
        error: Option<LaunchError>, cleanup_error: Option<Error>
    }
    CoreCleanup {
        core_id: String, observed_before: String, requested_after: CloseState,
        confirmed_after: Option<CloseState>, error: Option<Error>
    }
    SessionCleanup {
        complete: bool, requested_after: CloseState, confirmed_after: Option<CloseState>,
        cores: Vec<CoreCleanup>, native_error: Option<Error>, activity_error: Option<Error>,
        /// Simulator sessions: the simulator process was ended at close. A
        /// simulated target has no state after that, so `confirmed_after`
        /// stays null for them.
        #[serde(default, skip_serializing_if = "Option::is_none")] simulator_terminated: Option<bool>
    }
    NoSessionCleanup { complete: bool, session: NoSession }
    CoreDetach {
        core_id: String, observed_before: String, complete: bool, requested_after: CloseState,
        confirmed_after: Option<CloseState>, error: Option<Error>
    }
    AbandonedCore { core_id: String, process_released: bool, exit_error: Option<Error> }
    Abandonment {
        processes_released: bool, target_cleanup_confirmed: bool, requested_after: Unknown,
        cores: Vec<AbandonedCore>, control_error: Option<Error>, native_error: Option<Error>,
        activity_error: Option<Error>
    }
    RecoveredFirmware { core_id: String, result: FirmwareVerification }
    Recovery {
        previous_session_id: String, session: SessionStatus, previous_release: RecoveryRelease,
        firmware: Vec<RecoveredFirmware>, debug_intent_restored: bool, resumed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")] recovery: Option<RecoveryStatus>
    }
    RecoveryEntry {
        core_id: String, intent: DebugIntent, previous_number: Option<String>, number: Option<String>,
        state: RestoreState, error: Option<Error>
    }
    RecoveryStatus {
        state: RecoveryState, previous_session_id: Option<String>, session_id: Option<String>,
        cleanup: Option<SessionCleanup>, entries: Vec<RecoveryEntry>, error: Option<Error>, resumed: bool
    }
    SourceRefresh {
        elf: PathBuf, source_revision: u64, stop: Option<Stop>, firmware: FirmwareVerification,
        image_set: crate::images::ImageSet, image_identities: BTreeMap<String, String>, symbols_loaded: bool
    }
    RunState { state: String }
    AlreadyHalted { #[schemars(extend("const" = true))] already_halted: bool }
    AlreadyRunning { #[schemars(extend("const" = true))] already_running: bool }
    GroupSuccess { core_id: String, #[schemars(extend("const" = true))] ok: bool, response: ScopedRun }
    GroupFailure { core_id: String, #[schemars(extend("const" = false))] ok: bool, error: Error }
    ScopedRun {
        session_id: String, scope: Scope, state_revision: u64, stop_id: u64, result: RunResult
    }
    GroupResult { session_id: String, action: GroupAction, complete: bool, cores: Vec<GroupCore> }
    RegisterValue { name: Option<String>, number: String, value: String }
    Registers {
        registers: Vec<RegisterValue>,
        #[serde(default, skip_serializing_if = "Option::is_none")] inspection: Option<InspectionFrame>
    }
    /// Fields retain GDB MI spelling and string representation, including line/level.
    StackFrame {
        #[serde(default, skip_serializing_if = "Option::is_none")] presentation: Option<FramePresentation>,
        level: String, addr: String, func: Option<String>, file: Option<String>,
        fullname: Option<String>, line: Option<String>, arch: Option<String>, image_id: Option<String>
    }
    Stack { frames: Vec<StackFrame> }
    /// `context_id` goes in the `scope` of the inspection operations that accept a context.
    ContextOpened { context_id: String, label: Option<String>, #[schemars(length(max = 128))] frames: Vec<StackFrame> }
    /// `closed:false`: no such context; it had already ended.
    ContextClosed { context_id: String, closed: bool }
    /// What the loaded images say about their kernel. `kernel` is null when none
    /// of the known kernels' symbols are present. `tasks` and `saved_context` say
    /// whether `rtos.tasks` and `rtos.task.open` are implemented for this kernel
    /// and port; `reason` explains a false. `evidence` lists the symbols found and
    /// `missing` the ones the nearest known kernel still lacks.
    RtosDetection {
        kernel: Option<String>, evidence: Vec<String>, missing: Vec<String>,
        tasks: bool, saved_context: bool, layout: Option<String>, reason: Option<String>
    }
    /// Stack geometry as the kernel records it. `base` is the lowest address of the
    /// stack region; `pointer` is the stack pointer the kernel saved for a task that
    /// is not running. `high_water` counts the bytes at the base never written since
    /// the kernel filled the stack, so `used` and `usage_percent` are the most the
    /// task ever used, not its current depth. All three need `stack_usage:true`.
    RtosStack {
        base: String, size: Option<u32>, pointer: Option<String>, used: Option<u32>,
        high_water: Option<u32>, usage_percent: Option<u32>
    }
    /// The kernel object a blocked task waits for, when the kernel records one.
    /// `kind` is the kernel's word (`queue`, `mutex`, `semaphore`, ...); `name`
    /// comes from a registry or the object itself and is absent when unknown.
    RtosWait { address: String, kind: String, name: Option<String> }
    /// A FreeRTOS task notification slot: `state` 0 not waiting, 1 waiting, 2 received.
    RtosNotification { value: u32, state: u8 }
    /// A verified four-byte little-endian Embassy state word. Only zero, either
    /// mask or their union are valid. Queued alone is an unspawned slot.
    RtosSlotWatch { image_id: String, address: String, spawned_mask: u32, queued_mask: u32 }
    /// One task or static pool slot. Embassy reports `free`, `spawned`, `queued`
    /// or `unknown`, exposes `slot_watch`, and has no saved context. For kernel
    /// threads `address` identifies the task for `rtos.task.open`. `state` is one of
    /// `running`, `ready`, `blocked`, `suspended`, `terminated` or `unknown`, and
    /// `detail` is the kernel's own phrase for it (`Waiting for queue`, `Blocked
    /// indefinitely`, `Pending / Sleeping`). `priority` is the effective one in the
    /// kernel's own direction: FreeRTOS runs the higher number first, ThreadX and
    /// Zephyr the lower (Zephyr's are signed; negative ones are cooperative).
    /// `runtime` is the kernel's run-time counter in its own
    /// units; `run_count` counts ThreadX scheduler selections, not time.
    RtosTask {
        address: String, name: String, state: String, detail: Option<String>,
        priority: Option<i32>, base_priority: Option<i32>, number: Option<u32>,
        current: bool, stack: Option<RtosStack>, mutexes_held: Option<u32>,
        runtime: Option<u64>, run_count: Option<u32>, entry: Option<String>,
        wait: Option<RtosWait>, notifications: Vec<RtosNotification>, warnings: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] slot_watch: Option<RtosSlotWatch>
    }
    /// The inventory and what it cost: `reads` memory requests moving `bytes` in
    /// `elapsed_ms`. `truncated` means more tasks exist than `limit` allowed.
    /// `pointer_address` is where the kernel keeps its current-task pointer, so a
    /// client can sample it with `watch.read` or trace its writes with a DWT watch
    /// and name the values with `tasks`; `roster_address`/`roster_version` identify
    /// the task set those names belong to (`roster_changes_on_write` means any write
    /// there invalidates them). `switch_expression` is the expression for a
    /// write watchpoint that halts on a task switch.
    RtosTasks {
        kernel: String, version: Option<String>, layout: String,
        scheduler_running: bool, scheduler_suspended: bool, current: Option<String>,
        #[schemars(length(max = 256))] tasks: Vec<RtosTask>, truncated: bool,
        stack_fill: bool, stack_fill_reason: String, notes: Vec<String>,
        pointer_address: String, roster_address: Option<String>, roster_version: Option<u64>,
        roster_changes_on_write: bool, switch_expression: String,
        /// The name for a null current-task pointer, where the kernel has that state.
        idle_name: Option<String>,
        reads: u32, bytes: u64, elapsed_ms: u64
    }
    /// The registers decoded from a task's stack, in `context.open` order: r0 to r12,
    /// sp, lr, pc, xpsr; `fp` is d0 to d15 as 32 words when the port saved them.
    /// `layout` names the kernel port's frame layout that was decoded.
    RtosRegisters {
        layout: String, #[schemars(length(min = 17, max = 17))] core: Vec<Option<u32>>,
        #[schemars(length(max = 32))] fp: Vec<Option<u32>>, fpscr: Option<u32>, exc_return: Option<u32>
    }
    /// A task's saved context, opened: use `context_id` as `context.open` describes.
    RtosTaskContext {
        context_id: String, label: Option<String>, task: RtosTask, registers: RtosRegisters,
        #[schemars(length(max = 128))] frames: Vec<StackFrame>
    }
    SourceFile { file: Option<String>, fullname: Option<String> }
    /// `total` counts the files that match the filter; page with `next_offset`.
    SourceFiles { #[schemars(length(max = 512))] files: Vec<SourceFile>, total: u32, offset: u32, next_offset: Option<u32> }
    FrameSelection { level: u32, frame: Stop }
    Variable {
        #[serde(default, skip_serializing_if = "Option::is_none")] presentation: Option<VariablePresentation>,
        name: String, #[serde(rename = "type")] type_name: Option<String>,
        value: Option<String>, arg: Option<String>
    }
    /// Present for request-scoped frame reads; session/core/stop/state and saved
    /// context identities remain in the reply envelope. Thread IDs are GDB facts.
    InspectionFrame { frame: u32, thread_id: String, source_revision: u64 }
    Locals {
        #[serde(default, skip_serializing_if = "Option::is_none")] scope_variables: Option<Vec<Variable>>,
        variables: Vec<Variable>,
        #[serde(default, skip_serializing_if = "Option::is_none")] inspection: Option<InspectionFrame>
    }
    /// `expression` reads the variable with `expression.read`: its name, or `'file'::name` for a
    /// static, whose bare name can be ambiguous.
    GlobalVariable {
        #[serde(default, skip_serializing_if = "Option::is_none")] image_id: Option<String>,
        name: String, expression: String, #[serde(rename = "type")] kind: Option<String>,
        file: Option<String>, line: Option<u32>, is_static: bool
    }
    /// `complete:false` means `limit` was reached: narrow `filter` to see the rest.
    Globals { #[schemars(length(max = 200))] globals: Vec<GlobalVariable>, complete: bool }
    Expression {
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] inspection: Option<InspectionFrame>
    }
    MemoryBlock { begin: String, offset: String, end: String, contents: String }
    Memory { memory: Vec<MemoryBlock> }
    TraceSummaryException {
        num: u16, name: String, enter: u64, exit: u64, #[serde(rename = "return")] returned: u64, max_depth: u32
    }
    TraceSummaryExceptions { total: u64, max_depth: u32, #[schemars(length(max = 512))] rows: Vec<TraceSummaryException> }
    /// `increments` is the counter's total; `reports` the saved rows it came in.
    TraceSummaryCounter { counter: String, reports: u64, increments: u64 }
    TraceSummaryData { watch_index: u32, name: Option<String>, events: u64 }
    TraceSummarySource { file: String, line: u32 }
    TraceSummaryPc {
        pc: String, count: u64, image_id: Option<String>, function: Option<String>,
        function_start: Option<String>, source: Option<TraceSummarySource>
    }
    /// `source` is where the function starts.
    TraceSummaryFunction {
        function: String, image_id: String, function_start: String, samples: u64,
        source: Option<TraceSummarySource>
    }
    /// `total` counts every saved sample. `functions` is summed over the 4096 hottest
    /// addresses (`attributed` samples in a function, `unattributed` in none); `truncated`
    /// says more addresses were sampled than `pcs` lists. `symbols`: `current` when the
    /// capture's images are unchanged on disk, else `changed` or `missing` and no names.
    TraceSummaryProfile {
        total: u64, sleep: u64, distinct: u32, truncated: bool, symbols: String,
        attributed: u64, unattributed: u64,
        #[schemars(length(max = 512))] pcs: Vec<TraceSummaryPc>,
        #[schemars(length(max = 512))] functions: Vec<TraceSummaryFunction>
    }
    /// A saved capture in one reply. `health` holds the decoder's final counters and
    /// `configuration` the trace setup, both as saved; `trace_source` is the frozen image set.
    /// `duration_us` is the span of the saved event times, null when the capture had none.
    TraceSummary {
        recording: String, complete: bool, saving_stopped: Option<String>, cpu_hz: u32,
        events: u64, duration_us: Option<u64>, clock: Option<String>,
        configuration: serde_json::Value, health: serde_json::Value,
        exceptions: TraceSummaryExceptions, counters: Vec<TraceSummaryCounter>,
        data: Vec<TraceSummaryData>, text_events: u64, pc: TraceSummaryProfile,
        trace_source: serde_json::Value
    }
    /// `contents` is `length` bytes as hex, read through the watch `activity_id`. The new
    /// probe host needs no watch for it and names none. `core_state` is the core's state
    /// when the read returned.
    WatchRead {
        #[serde(default, skip_serializing_if = "Option::is_none")] activity_id: Option<String>,
        address: String, #[schemars(range(min = 1, max = 64))] length: u32,
        contents: String, core_state: String,
        /// As in a sample of a watch.
        #[serde(default, skip_serializing_if = "Option::is_none")] in_doubt: Option<bool>
    }
    /// `memory` is what the range reads back as after the write. A register can
    /// legitimately read back differently, so a mismatch is `verified:false`, not an error.
    MemoryWrite {
        address: u32, #[schemars(range(min = 1, max = 4096))] length: u32,
        memory: Vec<MemoryBlock>, verified: bool
    }
    Instruction {
        address: String, #[serde(rename = "func-name")] function: Option<String>,
        offset: Option<String>, inst: String, opcodes: String,
        /// The source line this instruction was compiled from, where the image has line information.
        #[serde(default, skip_serializing_if = "Option::is_none")] file: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] line: Option<u32>
    }
    Disassembly { instructions: Vec<Instruction> }
    Child {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(max = 8))] preview_children: Option<Vec<Child>>,
        #[serde(default, skip_serializing_if = "Option::is_none")] presentation: Option<VariablePresentation>,
        name: String, exp: String, numchild: String,
        #[serde(rename = "type")] type_name: Option<String>, value: Option<String>,
        /// GDB-resolved source expression; never derive an expression from `exp`.
        #[schemars(length(min = 1, max = 4095))]
        path_expression: Option<String>,
        /// Missing identities (including synthetic groups) cannot be expanded.
        path_error: Option<Error>
    }
    Children {
        #[serde(default, skip_serializing_if = "Option::is_none")] reported_total: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] presentation: Option<VariablePresentation>,
        #[serde(default, skip_serializing_if = "Option::is_none")] inspection: Option<InspectionFrame>,
        expression: String, #[serde(rename = "type")] type_name: Option<String>,
        value: Option<String>, total: String, from: u32,
        #[schemars(length(max = 128))] children: Vec<Child>, has_more: Option<String>
    }
    BreakpointLocation {
        number: Option<String>, enabled: Option<String>, addr: Option<String>,
        func: Option<String>, file: Option<String>, fullname: Option<String>, line: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] image_id: Option<String>
    }
    DebugPoint {
        /// Definition status from GDB; distinct from enabled/physical slot ownership.
        verified: bool, is_pending: bool, message: Option<String>, watch_kind: Option<WatchKind>,
        number: String, #[serde(rename = "type")] kind: Option<String>,
        disp: Option<String>, enabled: Option<String>, addr: Option<String>,
        /// Unique ELF address membership; not the core's current security state.
        #[serde(default, skip_serializing_if = "Option::is_none")] image_id: Option<String>,
        func: Option<String>, file: Option<String>, fullname: Option<String>, line: Option<String>,
        what: Option<String>, exp: Option<String>,
        /// How many times the core stopped at this point, counted by the debugger. A hit
        /// whose condition was zero resumes without a reported stop and is not counted.
        times: Option<String>,
        /// The condition of a code breakpoint, as the debugger holds it.
        #[serde(default, skip_serializing_if = "Option::is_none")] cond: Option<String>,
        #[serde(rename = "original-location")] original_location: Option<String>,
        /// GDB may bind one requested source line to several machine addresses.
        #[serde(default, skip_serializing_if = "Option::is_none")] locations: Option<Vec<BreakpointLocation>>,
        #[serde(rename = "thread-groups")] thread_groups: Option<Vec<String>>
    }
    Breakpoint { breakpoint: DebugPoint }
    Breakpoints { breakpoints: Vec<DebugPoint> }
    Watchpoint { watchpoint: DebugPoint }
    Watchpoints { watchpoints: Vec<DebugPoint> }
    RemovedPoint { removed: String }
    FaultConfiguration {
        requested: Vec<String>, enabled: Vec<String>, supported: Vec<String>,
        /// Grouped classes: usage means any state/chk/nocp component is present.
        /// Raw enabled/supported lists above retain exact component evidence.
        enabled_classes: Vec<String>, supported_classes: Vec<String>,
        /// What the native side identified the core as: its name (`Cortex-M7`), its
        /// architecture profile (`armv7-m`, `armv8-m mainline`) and whether it has an FPU.
        #[serde(default, skip_serializing_if="Option::is_none")] core: Option<String>,
        #[serde(default, skip_serializing_if="Option::is_none")] profile: Option<String>,
        #[serde(default, skip_serializing_if="Option::is_none")] fpu: Option<bool>
    }
    /// Native fault report fields depend on the core architecture and native schema.
    FaultAnalysis { report: BTreeMap<String, Value>, fault_evidence: bool, provenance: String }
    /// `kind` is `live_memory`, `pc_profile`, `itm_text`, `hardware_trace`, `domain` or `recorder`.
    /// `domain` is present for a domain activity; `internal` marks a watch the
    /// engine started for its own reads, which a client's `watch.start` replaces.
    ActivityStatus {
        activity_id: String, session_id: String, kind: String, core_id: String, state: String,
        samples: u64, retained: usize, history_limit: usize, evicted: u64, discarded: u64,
        error: Option<Error>, cleanup_error: Option<Error>, trace: Option<TraceStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")] recording: Option<WatchRecordingStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")] domain: Option<crate::domain::Status>,
        #[serde(default, skip_serializing_if = "Option::is_none")] recorder: Option<crate::recorder::Status>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")] internal: bool,
        /// Entries that were read before and cannot be read now. They are tried again.
        #[serde(default, skip_serializing_if = "Vec::is_empty")] entry_errors: Vec<EntryError>
    }
    EntryError { entry_index: usize, error: Error }
    WatchRecordingStatus {
        path: PathBuf, format: String, samples_written: u64, bytes_written: u64,
        max_bytes: u64, finalized: bool, error: Option<Error>
    }
    TraceStatus {
        output: PathBuf, recording: PathBuf, finalized: bool,
        /// Decoder confirmed no events; no successful recording is implied.
        empty: bool,
        source_manifest: PathBuf, source_revision: u64, image_set: crate::images::ImageSet,
        image_identities: BTreeMap<String, String>, image_attribution: String,
        cpu_hz: u32, trace_hz: Option<u32>, requested_swo_hz: u32, applied_swo_hz: u32,
        itm_port: u32,
        /// The stimulus ports enabled and reported as text, as a mask; 0 when ITM text is off.
        itm_ports: u32,
        itm_enabled: bool,
        /// The capture took over an ITM it found enabled (`adopt_itm`); it leaves it disabled.
        itm_adopted: bool,
        exceptions: bool, counters: Vec<crate::operations::CounterName>,
        watches: Vec<crate::dwt::Watch>, applied_watches: Vec<crate::dwt::AppliedWatch>,
        /// Requested and applied DWT PC sampling interval in cycles; 0 is off.
        pc_sample_cycles: u32, applied_pc_sample_cycles: u32,
        /// ITM local timestamp prescaler; 0 is off.
        timestamps: u32,
        continuous: bool, duration_ms: Option<u64>, clock_core_id: String,
        native_bytes: u64, native_dropped: u64, decoder_health: Option<TraceHealth>,
        /// Set when a continuous capture reached a recording limit: `raw_limit` or
        /// `database_limit`. The capture goes on live; the file holds its beginning.
        #[schemars(extend("enum" = ["raw_limit", "database_limit", null]))] saving_stopped: Option<String>
    }
    TraceHealth {
        bytes_per_s: f64, share_pct: f64, overflows: u64, rejected: u64,
        clipped: u64, resyncs: u64, corrupt_bytes: u64,
        /// The new probe host says what did not arrive. Without it nobody knows that, and
        /// then these are absent and not zero.
        #[serde(default, skip_serializing_if = "Option::is_none")] gaps: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")] missing_bytes: Option<u64>,
        /// Gaps of which nobody can say how long they are.
        #[serde(default, skip_serializing_if = "Option::is_none")] unsized_gaps: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")] target_resets: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")] unjoinable_blocks: Option<u64>,
        /// Blocks for which the probe cannot say whether it lost something.
        #[serde(default, skip_serializing_if = "Option::is_none")] loss_not_reported: Option<u64>,
        /// All bytes that have come.
        #[serde(default, skip_serializing_if = "Option::is_none")] bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")] waiting_for_sync: Option<bool>
    }
    TraceAttribution {
        image_id: Option<String>, candidates: Vec<String>,
        #[schemars(extend("enum" = ["no_address", "unmapped", "unique", "ambiguous"]))] outcome: String,
        #[schemars(extend("enum" = ["unknown"]))] security_state: String
    }
    /// Cumulative decoder packet counts, as in BKPT-Debug. Not exact durations.
    TraceExceptionCount { #[schemars(range(max=511))] num: u16, #[schemars(length(max=64))] name: String, enter: u64, exit: u64, #[serde(rename="return")] returned: u64, max_depth: u32 }
    TraceExceptions { total: u64, max_depth: u32, #[schemars(length(max=512))] exceptions: Vec<TraceExceptionCount>, loss_epoch: u64 }
    TraceCounters { loss_epoch: u64, cpi: u64, exc: u64, sleep: u64, lsu: u64, fold: u64, cyc: u64 }
    TraceDataEvent {
        #[schemars(range(max=3))] watch_index: u8,
        #[schemars(range(max=3))] comparator: u8,
        name: String, address: String,
        #[schemars(extend("enum" = ["data", "pc", "address"]))] kind: String,
        value: Option<u32>, pc: Option<u32>, address_offset: Option<u16>,
        write: Option<bool>, size: u8, t_us: u64,
        timestamp_valid: bool, degraded: bool, loss_epoch: u64,
        attribution: TraceAttribution
    }
    TraceData { total: u64, evicted: u64, #[schemars(length(max=128))] events: Vec<TraceDataEvent> }
    HardwareTraceSample { exceptions: Option<TraceExceptions>, counters: Option<TraceCounters>, data: Option<TraceData>, attribution: TraceAttribution }
    ItmText { port: u32, t_us: u64, text: String, attribution: TraceAttribution }
    ActivityList { activities: Vec<ActivityStatus> }
    SampleSymbol {
        name: String, image_id: String, byte_size: u32,
        /// Opaque identity of the supported DWARF layout, not a value decoder.
        /// None means layout unavailable; ELF symbol size alone proves no type.
        layout_identity: Option<String>, #[serde(skip_serializing_if="Option::is_none")] scalar_type: Option<crate::inspection::ScalarType>
    }
    SamplePeripheral {
        svd: PathBuf, svd_identity: String, device: String, peripheral: String,
        register: String, size_bits: u32, access: String, read_actions: Vec<String>
    }
    SvdRegister {
        peripheral: String, register: String, description: String,
        address: Option<String>, metadata: Option<SamplePeripheral>,
        requires_consent: bool, error: Option<Error>,
        display_name: Option<String>, reset_value: Option<u32>, base_address: Option<u32>, address_offset: Option<u32>,
        #[schemars(length(max=32))] fields: Vec<SvdField>, fields_error: Option<Error>,
        /// Display prose of the register's peripheral, inherited from the peripheral it derives from
        /// when it names none. Repeated on each of its registers; absent when the SVD has none.
        #[serde(default, skip_serializing_if = "Option::is_none")] peripheral_description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] group_name: Option<String>
    }
    SvdField {
        name:String, description:String, bit_offset:u32, bit_width:u32, access:String, read_action:Option<String>,
        #[schemars(length(max=64))] enumerated_values:Vec<SvdEnum>
    }
    SvdEnum {name:String,description:String,value:Option<u32>,is_default:bool}
    SvdRegisters {
        svd: PathBuf, svd_identity: String, device: String,
        total: u32, offset: u32, next_offset: Option<u32>, registers: Vec<SvdRegister>
    }
    SampleValue {
        #[serde(default, skip_serializing_if = "Option::is_none")] label: Option<String>,
        /// Request order: raw ranges, symbols, then peripherals. Only freshly read entries are present.
        entry_index: usize, interval_ms: u64, host_begin_us: u64, host_end_us: u64,
        address: String, length: u32, contents: String, symbol: Option<SampleSymbol>,
        peripheral: Option<SamplePeripheral>, scalar: Option<crate::inspection::Scalar>,
        #[schemars(extend("enum" = ["unknown", "none-described", "side-effects"]))] read_effects: String,
        /// Whether the core was asleep when it was read, where that is known. A sleep that is
        /// shorter than the time between two looks can be missed.
        #[serde(default, skip_serializing_if = "Option::is_none")] asleep: Option<bool>,
        /// Some chips give wrong bytes without an error while a core sleeps. True when that
        /// can have happened here: it is such a chip, and its program sleeps now and then.
        /// Absent when nobody knows it for this chip or has not seen the program sleep yet.
        #[serde(default, skip_serializing_if = "Option::is_none")] in_doubt: Option<bool>
    }
    PcSource { file: String, line: u32 }
    PcCount {
        pc: String, count: u32,
        /// Attribution is present only for a unique mapping in the sample's frozen image set.
        #[serde(skip_serializing_if="Option::is_none")] image_id: Option<String>,
        #[serde(skip_serializing_if="Option::is_none")] function: Option<String>,
        #[serde(skip_serializing_if="Option::is_none")] function_start: Option<String>,
        #[serde(skip_serializing_if="Option::is_none")] source: Option<PcSource>
    }
    PcProfile {
        total: u32, sleep: u32, native_reads_per_second: u32, pcs: Vec<PcCount>,
        source: String, statistical: bool, support_observed: bool,
        /// On-chip PC sampling only: where this histogram sits on the sample clock
        /// (samples are periodic, so their count is target time) and how long it spans.
        #[serde(default, skip_serializing_if="Option::is_none")] start_us: Option<u64>,
        #[serde(default, skip_serializing_if="Option::is_none")] span_us: Option<u64>
    }
    /// `domain` carries a domain activity's analysis frame; its `values` are then empty.
    Sample {
        sequence: u64, session_id: String, core_id: String, state_revision: u64,
        source_revision: u64, elf: Option<PathBuf>, core_state: String, provenance: String,
        image_set: Option<crate::images::ImageSet>, image_identities: Option<BTreeMap<String, String>>,
        clock: String, host_begin_us: u64, host_end_us: u64, atomic: bool,
        /// Maps activity-monotonic sample times into the session recording clock.
        #[serde(default, skip_serializing_if = "Option::is_none")] recording_origin_ns: Option<String>,
        values: Vec<SampleValue>, profile: Option<PcProfile>, itm: Option<ItmText>, hardware: Option<HardwareTraceSample>,
        #[serde(default, skip_serializing_if = "Option::is_none")] domain: Option<crate::domain::Frame>
    }
    ActivityRead {
        activity: ActivityStatus, samples: Vec<Sample>, oldest_sequence: u64, lost_before_cursor: u64
    }
    OperationDescription {
        name: String, introduced: String, scope: String, requires_session: bool,
        requires_halt: bool, effect: String, description: String,
        arguments: BTreeMap<String, Value>, result: BTreeMap<String, Value>
    }
    Initialized {
        initialized: bool, capabilities: Vec<OperationDescription>,
        /// The kinds of probes that this Toolkit works with. An older one does not say it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        probes: Vec<crate::capabilities::ProbeSupport>
    }
    Capabilities { operations: Vec<OperationDescription>, limitations: Vec<String> }
    Success {
        id: String, #[schemars(extend("const" = true))] ok: bool, result: Value,
        session_id: Option<String>, scope: Option<Scope>, state_revision: Option<u64>, stop_id: Option<u64>
    }
    Failure { id: ResponseId, #[schemars(extend("const" = false))] ok: bool, error: Error }
    Hello { r#type: HelloType, protocol: crate::operations::ProtocolVersion, toolkit: String, max_message_bytes: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")] identity: Option<crate::identity::Identity>
    }
    CoreEvent { r#type: EventType, event: CoreEventName, seq: String, session_id: String, core: CoreState }
    SessionOpened { r#type: EventType, event: String, seq: String, session_id: String, cores: Vec<CoreState> }
    SessionClosed { r#type: EventType, event: String, seq: String, session_id: String, cleanup: SessionCleanup }
    SessionRecovered { r#type: EventType, event: String, seq: String, result: Recovery }
    TargetLaunch { r#type: EventType, event: String, seq: String, session_id: String, result: LaunchStatus }
    CoreError { r#type: EventType, event: String, seq: String, session_id: String, scope: Scope, error: Error }
    StreamingStatusEvent { r#type: EventType, event: String, seq: String, session_id: String, result: StreamingStatus }
    ActivityStateEvent { r#type: EventType, event: String, seq: String, session_id: String, result: ActivityStatus }
    ActivitySampleEvent { r#type: EventType, event: String, seq: String, session_id: String, activity_id: String, sample: Sample }
    ActivitySamplesEvent { r#type: EventType, event: String, seq: String, session_id: String, activity_id: String,
        #[schemars(length(min = 1, max = 64))] samples: Vec<Sample> }
    /// Bytes drained from a ViewAlyzer recorder ring, in stream order: `offset` is the
    /// position of the first byte; `data` is lowercase hex. The core fields describe the
    /// moment of publication, so the last event before a halt's `paused` state ends at the stop.
    RecorderMetadataEvent { r#type: EventType, event: String, seq: String, session_id: String, activity_id: String,
        offset: u64, metadata: crate::recorder::Metadata }
    RecorderBytesEvent { r#type: EventType, event: String, seq: String, session_id: String, activity_id: String,
        sequence: u64, core_id: String, core_state: String, state_revision: u64, stop_id: u64,
        offset: u64, data: String, dropped_packets: u32 }
    Diagnostic { r#type: EventType, event: String, seq: String, session_id: String, scope: Option<Scope>, source: String, message: String }
    TargetLost { r#type: EventType, event: String, seq: String, session_id: String, message: String }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchKind {
    Read,
    Write,
    Access,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecurityState {
    Secure,
    Nonsecure,
    NotImplemented,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecureDebug {
    Enabled,
    Disabled,
    NotImplemented,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecurityEnabled {
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RecoveryRelease {
    Clean(SessionCleanup),
    Abandoned(Abandonment),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "args", rename_all = "snake_case")]
pub enum DebugIntent {
    Breakpoint(crate::operations::Breakpoint),
    Watchpoint(crate::operations::Watchpoint),
    FaultCatch(crate::operations::FaultConfigure),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryState {
    None,
    Releasing,
    Pending,
    Complete,
    Blocked,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestoreState {
    Pending,
    Restored,
    Failed,
    Uncertain,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ResponseId {
    Identified(String),
    Unidentified(()),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum HelloType {
    Hello,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EventType {
    Event,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CoreEventName {
    Idle,
    Connecting,
    Running,
    Halted,
    Resetting,
    ResetHeld,
    WaitingForBoot,
    Unknown,
    Unavailable,
    Failed,
    Closed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Unknown {
    Unknown,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NoSession {
    None,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ResetIssued {
    Known(bool),
    Unknown(Unknown),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum LaunchError {
    Structured(Error),
    Message(String),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Cleanup {
    Session(SessionCleanup),
    None(NoSessionCleanup),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RunResult {
    Stop(Box<Stop>),
    State(RunState),
    Halted(AlreadyHalted),
    Running(AlreadyRunning),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum GroupCore {
    Success(Box<GroupSuccess>),
    Failure(GroupFailure),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Response {
    Success(Success),
    Failure(Failure),
}

/// Every directory entry must have an explicit result contract. Unknown operation
/// names return None; they must never acquire an unrestricted success schema.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LicenseStatus {
    pub licensed: bool,
    pub reason: String,
    pub authority: Option<String>,
    pub valid_for_ms: u64,
    pub max_recording_seconds: u32,
    pub cooldown_seconds: u32,
    pub restart_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StreamingStatus {
    pub version: u8,
    pub entitlement: String,
    pub state: String,
    pub generation: u64,
    pub remaining_ms: u32,
    pub retry_after_ms: u32,
    pub reason: String,
    pub max_recording_seconds: u32,
    pub cooldown_seconds: u32,
    #[serde(default)]
    pub restart_required: bool,
}

pub fn result_schema(name: &str) -> Option<Value> {
    macro_rules! schema {
        ($ty:ty) => {
            serde_json::to_value(schema_for!($ty)).unwrap()
        };
    }
    Some(match name {
        "ntrace.capture" => schema!(crate::ntrace::Captured),
        "ntrace.decode" => schema!(crate::ntrace::Decoded),
        "etm.configure" | "etm.discover" | "etm.status" | "etm.arm" | "etm.disarm" => {
            schema!(crate::etm::Status)
        }
        "etm.snapshot" => schema!(crate::etm::SnapshotResult),
        "etm.decode" => schema!(crate::etm::DecodeResult),
        "symbols.list" => schema!(crate::inspection::Symbols),
        "symbol.info" => schema!(crate::inspection::SymbolResult),
        "elf.symbols" => schema!(crate::inspection::FileSymbols),
        "elf.memory" => schema!(crate::inspection::MemoryLayout),
        "memory.resolve" => schema!(crate::inspection::Address),
        "etm.recordings" => schema!(crate::etm_catalog::Response),
        "etm.query" => schema!(crate::etm_query::Response),
        "etm.read" => schema!(crate::etm::Page),
        "initialize" => schema!(Initialized),
        "capabilities" => schema!(Capabilities),
        "license.status" => schema!(LicenseStatus),
        "svd.registers" => schema!(SvdRegisters),
        "probe.list" => schema!(crate::discovery::ProbeList),
        "simulator.providers" => schema!(crate::simulator::ProviderList),
        "simulator.inspect" => schema!(crate::simulator::Inspection),
        "target.scan" => schema!(crate::discovery::ScanResult),
        "session.open" | "session.status" | "core.list" => schema!(SessionStatus),
        "recording.mark" => schema!(crate::recording::Marked),
        "session.close" | "engine.exit" => schema!(Cleanup),
        "core.detach" => schema!(CoreDetach),
        "core.resources" => schema!(crate::resources::Resources),
        "session.recover" => schema!(Recovery),
        "session.recovery" | "session.restore" => schema!(RecoveryStatus),
        "target.restart" => schema!(LaunchStatus),
        "firmware.verify" => schema!(FirmwareVerification),
        "source.refresh" => schema!(SourceRefresh),
        "run.group" => schema!(GroupResult),
        "run.continue" | "run.pause" | "run.step" | "run.wait" | "run.to" => schema!(RunResult),
        "registers.read" => schema!(Registers),
        "security.read" => schema!(Security),
        "registers.system" => schema!(SystemRegisters),
        "stack.list" => schema!(Stack),
        "context.open" => schema!(ContextOpened),
        "context.close" => schema!(ContextClosed),
        "rtos.detect" => schema!(RtosDetection),
        "rtos.tasks" => schema!(RtosTasks),
        "rtos.task.open" => schema!(RtosTaskContext),
        "source.files" => schema!(SourceFiles),
        "frame.select" => schema!(FrameSelection),
        "variables.locals" => schema!(Locals),
        "variables.globals" => schema!(Globals),
        "variables.children" => schema!(Children),
        "expression.read" | "expression.write" => schema!(Expression),
        "memory.read" => schema!(Memory),
        "watch.read" => schema!(WatchRead),
        "trace.summary" => schema!(TraceSummary),
        "memory.write" => schema!(MemoryWrite),
        "memory.disassemble" => schema!(Disassembly),
        "breakpoint.add" | "breakpoint.condition" => schema!(Breakpoint),
        "breakpoint.list" => schema!(Breakpoints),
        "watchpoint.add" => schema!(Watchpoint),
        "watchpoint.list" => schema!(Watchpoints),
        "breakpoint.remove" | "watchpoint.remove" => schema!(RemovedPoint),
        "fault.configure" => schema!(FaultConfiguration),
        "fault.analyze" => schema!(FaultAnalysis),
        "trace.start" | "profile.start" | "watch.start" | "domain.start" | "recorder.start"
        | "activity.stop" | "activity.wait" => {
            schema!(ActivityStatus)
        }
        "bench.status" => schema!(crate::bench::Status),
        "bench.history" => schema!(crate::bench::HistoryPage),
        "bench.discover" => schema!(crate::bench::Discovery),
        "bench.measure" => schema!(crate::bench::Reading),
        "bench.watch.start" => schema!(crate::bench::WatchStarted),
        "bench.watch.stop" => schema!(crate::bench::WatchStopped),
        "bench.release" => schema!(crate::bench::Released),
        "domain.validate" => schema!(crate::domain::Validation),
        "domain.plan" => schema!(crate::domain::SamplingPlan),
        "domain.action" => schema!(crate::domain::ActionResult),
        "activity.list" => schema!(ActivityList),
        "activity.read" => schema!(ActivityRead),
        _ => return None,
    })
}

pub fn result_schemas() -> Value {
    Value::Object(
        crate::Operation::names()
            .iter()
            .map(|name| {
                (
                    (*name).to_owned(),
                    result_schema(name).expect("operation needs a result contract"),
                )
            })
            .collect(),
    )
}

pub fn envelope_schema() -> Value {
    json!(schema_for!(Response))
}

pub fn event_schemas() -> Value {
    let mut events = json!({
        "session_opened":schema_for!(SessionOpened), "session_closed":schema_for!(SessionClosed),
        "session_recovered":schema_for!(SessionRecovered), "target_launch":schema_for!(TargetLaunch),
        "streaming_status":schema_for!(StreamingStatusEvent), "core_error":schema_for!(CoreError), "activity_state":schema_for!(ActivityStateEvent),
        "activity_sample":schema_for!(ActivitySampleEvent), "activity_samples":schema_for!(ActivitySamplesEvent), "diagnostic":schema_for!(Diagnostic),
        "target_lost":schema_for!(TargetLost), "etm_history":schema_for!(crate::etm::HistoryEvent),
        "recorder_metadata":schema_for!(RecorderMetadataEvent),
        "recorder_bytes":schema_for!(RecorderBytesEvent),
        "bench_reading":schema_for!(crate::bench::ReadingEvent), "bench_samples":schema_for!(crate::bench::SamplesEvent),
        "bench_watch":schema_for!(crate::bench::WatchEvent), "bench_helper":schema_for!(crate::bench::HelperEvent)
    });
    for name in [
        "idle",
        "connecting",
        "running",
        "halted",
        "resetting",
        "reset-held",
        "waiting-for-boot",
        "unknown",
        "unavailable",
        "failed",
        "closed",
    ] {
        events[name] = json!(schema_for!(CoreEvent));
    }
    for (name, schema) in events.as_object_mut().unwrap() {
        schema["properties"]["event"] = json!({"const":name});
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_status_preserves_preset_results_and_accepts_older_replies() {
        let mut value = json!({"session_id":"s", "state":"active", "probe":{"kind":"stlink","serial":"p"},
            "cores":[], "launch":{"state":"idle"},
            "capabilities":{"target_reset_reason":"", "after":["halt"], "report":{"target":{},"cores":[]}}});
        assert!(serde_json::from_value::<SessionStatus>(value.clone())
            .unwrap()
            .breakpoints
            .is_empty());
        value["breakpoints"] = json!({"ap0:0xe000e000":[
            {"location":"main.c:10","image_id":"app","breakpoint":{"number":"2","line":"12","fullname":"main.c","addr":"0x08000020","enabled":"y","verified":true,"is_pending":false}},
            {"location":"main.c:20","image_id":"app","error":{"code":"not_found","message":"No executable line"}}
        ]});
        let status: SessionStatus = serde_json::from_value(value).unwrap();
        let rows = &status.breakpoints["ap0:0xe000e000"];
        assert_eq!(rows[0].location, "main.c:10");
        assert_eq!(
            rows[0].breakpoint.as_ref().unwrap().line.as_deref(),
            Some("12")
        );
        assert_eq!(rows[1].error.as_ref().unwrap().code, "not_found");
        assert_eq!(
            serde_json::to_value(status).unwrap()["breakpoints"]["ap0:0xe000e000"][0]["image_id"],
            "app"
        );
    }
    #[test]
    fn complete_directory_without_unbounded_fallback() {
        let schemas = result_schemas();
        assert_eq!(
            schemas.as_object().unwrap().len(),
            crate::Operation::names().len()
        );
        for op in crate::operations() {
            assert_eq!(op["result"], schemas[op["name"].as_str().unwrap()]);
        }
        assert!(result_schema("invented.operation").is_none());
        assert!(serde_json::to_vec(&crate::schemas()).unwrap().len() < crate::MAX_MESSAGE_BYTES);
    }
    #[test]
    fn hello_retains_optional_engine_identity_without_requiring_it_from_older_engines() {
        let mut value = crate::hello();
        value.as_object_mut().unwrap().remove("identity");
        assert!(serde_json::from_value::<Hello>(value.clone()).unwrap().identity.is_none());
        value["identity"] = json!({"package_version":"0.1.0","build_id":"build-a",
            "protocol":{"major":1,"minor":0},"schema_version":1,"schema_id":"schema-a"});
        let hello: Hello = serde_json::from_value(value).unwrap();
        assert_eq!(hello.identity.unwrap().schema_id,"schema-a");
    }
    #[test]
    fn typed_records_reject_incorrect_core_and_acquisition_fields() {
        assert!(serde_json::from_value::<ActivityStatus>(
            json!({"activity_id":"a","state":"completed"})
        )
        .is_err());
        assert!(serde_json::from_value::<CoreState>(json!({"core_id":"a","state":"halted","state_revision":"1","stop_id":1,"elf":"a.elf","source_revision":1})).is_err());
        assert!(serde_json::from_value::<PcProfile>(json!({"total":0,"sleep":0,"native_reads_per_second":1,"pcs":[{"pc":"0x08000000","count":"1"}],"source":"dwt-pcsr","statistical":true,"support_observed":true})).is_err());
    }
}
