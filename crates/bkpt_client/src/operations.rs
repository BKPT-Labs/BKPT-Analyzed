// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed bindings for debugger views and instruction history. Arguments and results belong to
//! bkpt-protocol; these markers only pair a command name with those existing types.
use bkpt_protocol::{bench, discovery as d, operations as a, results as r};
use serde::{de::DeserializeOwned, Serialize};

mod sealed {
    pub trait Sealed {}
}
pub trait Operation: sealed::Sealed + Send + 'static {
    type Arguments: Serialize + Send;
    type Output: DeserializeOwned + Send;
    const NAME: &'static str;
}

macro_rules! bindings {
    ($( $name:ident : $wire:literal, $args:ty => $result:ty; )*) => {$ (
        pub struct $name;
        impl sealed::Sealed for $name {}
        impl Operation for $name {
            type Arguments = $args;
            type Output = $result;
            const NAME: &'static str = $wire;
        }
    )*};
}
bindings! {
    Initialize: "initialize", a::Initialize => r::Initialized;
    Capabilities: "capabilities", a::Empty => r::Capabilities;
    ProbeList: "probe.list", d::ListProbes => d::ProbeList;
    TargetScan: "target.scan", d::Scan => d::ScanResult;
    SimulatorProviders: "simulator.providers", a::Empty => bkpt_protocol::simulator::ProviderList;
    SimulatorInspect: "simulator.inspect", bkpt_protocol::simulator::Inspect => bkpt_protocol::simulator::Inspection;
    SessionOpen: "session.open", bkpt_protocol::DebugConfig => r::SessionStatus;
    SessionStatus: "session.status", a::Empty => r::SessionStatus;
    RecordingMark: "recording.mark", a::RecordingMark => bkpt_protocol::recording::Marked;
    CoreList: "core.list", a::Empty => r::SessionStatus;
    SessionClose: "session.close", a::Close => r::Cleanup;
    EngineExit: "engine.exit", a::Close => r::Cleanup;
    Continue: "run.continue", a::Continue => r::RunResult;
    Pause: "run.pause", a::Empty => r::RunResult;
    Wait: "run.wait", a::Empty => r::RunResult;
    Step: "run.step", a::Step => r::RunResult;
    RunTo: "run.to", a::RunTo => r::RunResult;
    Group: "run.group", a::RunGroup => r::GroupResult;
    Stack: "stack.list", a::Stack => r::Stack;
    Locals: "variables.locals", a::Locals => r::Locals;
    Globals: "variables.globals", a::Globals => r::Globals;
    Expression: "expression.read", a::Expression => r::Expression;
    ExpressionWrite: "expression.write", a::ExpressionWrite => r::Expression;
    Children: "variables.children", a::Children => r::Children;
    Registers: "registers.read", a::Empty => r::Registers;
    SystemRegisters: "registers.system", a::Empty => r::SystemRegisters;
    SecurityRead: "security.read", a::Empty => r::Security;
    Memory: "memory.read", a::Memory => r::Memory;
    MemoryWrite: "memory.write", a::MemoryWrite => r::MemoryWrite;
    SymbolInfo: "symbol.info", bkpt_protocol::inspection::SymbolInfo => bkpt_protocol::inspection::SymbolResult;
    MemoryResolve: "memory.resolve", bkpt_protocol::inspection::ResolveAddress => bkpt_protocol::inspection::Address;
    SymbolsList: "symbols.list", bkpt_protocol::inspection::SymbolsList => bkpt_protocol::inspection::Symbols;
    ElfDisassemble: "elf.disassemble", bkpt_protocol::inspection::ElfDisassemble => bkpt_protocol::results::ElfDisassembly;
    ElfSymbols: "elf.symbols", bkpt_protocol::inspection::ElfSymbols => bkpt_protocol::inspection::FileSymbols;
    SvdRegisters: "svd.registers", a::SvdRegisters => r::SvdRegisters;
    WatchStart: "watch.start", a::WatchStart => r::ActivityStatus;
    ProfileStart: "profile.start", a::ProfileStart => r::ActivityStatus;
    RecorderStart: "recorder.start", a::RecorderStart => r::ActivityStatus;
    CoreResources: "core.resources", a::Empty => bkpt_protocol::resources::Resources;
    TraceStart: "trace.start", a::TraceStart => r::ActivityStatus;
    EtmDiscover: "etm.discover", a::Empty => bkpt_protocol::etm::Status;
    EtmStatus: "etm.status", a::Empty => bkpt_protocol::etm::Status;
    EtmArm: "etm.arm", bkpt_protocol::etm::Arm => bkpt_protocol::etm::Status;
    EtmConfigure: "etm.configure", bkpt_protocol::etm::AutoDecode => bkpt_protocol::etm::Status;
    EtmSnapshot: "etm.snapshot", bkpt_protocol::etm::Snapshot => bkpt_protocol::etm::SnapshotResult;
    EtmDisarm: "etm.disarm", a::Empty => bkpt_protocol::etm::Status;
    EtmDecode: "etm.decode", bkpt_protocol::etm::Decode => bkpt_protocol::etm::DecodeResult;
    EtmRead: "etm.read", bkpt_protocol::etm::Read => bkpt_protocol::etm::Page;
    EtmRecordings: "etm.recordings", bkpt_protocol::etm_catalog::Request => bkpt_protocol::etm_catalog::Response;
    EtmQuery: "etm.query", bkpt_protocol::etm_query::Request => bkpt_protocol::etm_query::Response;
    ActivityStop: "activity.stop", a::ActivityId => r::ActivityStatus;
    ActivityRead: "activity.read", a::ActivityRead => r::ActivityRead;
    Disassemble: "memory.disassemble", a::Disassemble => r::Disassembly;
    FaultConfigure: "fault.configure", a::FaultConfigure => r::FaultConfiguration;
    FaultAnalyze: "fault.analyze", a::FaultAnalyze => r::FaultAnalysis;
    Breakpoints: "breakpoint.list", a::Empty => r::Breakpoints;
    BreakpointAdd: "breakpoint.add", a::Breakpoint => r::Breakpoint;
    BreakpointRemove: "breakpoint.remove", a::Number => r::RemovedPoint;
    Watchpoints: "watchpoint.list", a::Empty => r::Watchpoints;
    WatchpointAdd: "watchpoint.add", a::Watchpoint => r::Watchpoint;
    WatchpointRemove: "watchpoint.remove", a::Number => r::RemovedPoint;
    ContextOpen: "context.open", a::ContextOpen => r::ContextOpened;
    ContextClose: "context.close", a::ContextClose => r::ContextClosed;
    RtosDetect: "rtos.detect", a::Empty => r::RtosDetection;
    RtosTasks: "rtos.tasks", a::RtosTasks => r::RtosTasks;
    RtosTaskOpen: "rtos.task.open", a::RtosTaskOpen => r::RtosTaskContext;
    SourceRefresh: "source.refresh", a::SourceRefresh => r::SourceRefresh;
    FirmwareVerify: "firmware.verify", a::Empty => r::FirmwareVerification;
    BenchStatus: "bench.status", a::Empty => bench::Status;
    BenchHistory: "bench.history", bench::History => bench::HistoryPage;
    BenchDiscover: "bench.discover", a::Empty => bench::Discovery;
    BenchMeasure: "bench.measure", bench::Measure => bench::Reading;
    BenchWatchStart: "bench.watch.start", bench::WatchStart => bench::WatchStarted;
    BenchWatchStop: "bench.watch.stop", bench::WatchStop => bench::WatchStopped;
    BenchRelease: "bench.release", bench::Release => bench::Released;
}
