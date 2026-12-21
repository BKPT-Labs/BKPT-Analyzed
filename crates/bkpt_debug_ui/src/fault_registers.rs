// SPDX-License-Identifier: GPL-3.0-or-later
//! Architectural fields in the captured Cortex-M system register bank.
type Field = (u8, u8, &'static str, &'static str, &'static str);
pub(super) fn register(name: &str) -> Option<(&'static str, &'static str, &'static [Field])> {
    Some(match name {
        "CPUID" => ("CPU identification", "0xE000ED00", &[
            (24, 31, "IMPLEMENTER", "Processor implementer code.", ""),
            (20, 23, "VARIANT", "Major revision number.", ""),
            (16, 19, "ARCHITECTURE", "Architecture encoding.", ""),
            (4, 15, "PARTNO", "Processor part number.", ""),
            (0, 3, "REVISION", "Minor revision number.", ""),
        ]),
        "AIRCR" => ("Application interrupt and reset control", "0xE000ED0C", &[
            (15, 15, "ENDIANNESS", "Data endianness. One indicates big endian.", ""),
            (8, 10, "PRIGROUP", "Priority grouping for preemption and subpriority.", "Mainline"),
        ]),
        "SCR" => ("System control", "0xE000ED10", &[
            (1, 1, "SLEEPONEXIT", "Sleep on return to thread mode.", ""),
            (2, 2, "SLEEPDEEP", "Select deep sleep.", ""),
            (4, 4, "SEVONPEND", "A newly pending exception signals an event.", ""),
        ]),
        "CCR" => ("Configuration and control", "0xE000ED14", &[
            (3, 3, "UNALIGN_TRP", "Trap unaligned data accesses.", ""),
            (4, 4, "DIV_0_TRP", "Trap integer division by zero.", "Mainline"),
            (9, 9, "STKALIGN", "Align exception stacks to eight bytes.", ""),
        ]),
        "MPU_TYPE" => ("Memory protection unit type", "0xE000ED90", &[
            (8, 15, "DREGION", "Number of supported data regions.", ""),
        ]),
        "MPU_CTRL" => ("Memory protection control", "0xE000ED94", &[
            (0, 0, "ENABLE", "Memory protection enabled.", ""),
            (1, 1, "HFNMIENA", "Apply protection during HardFault and NMI.", ""),
            (2, 2, "PRIVDEFENA", "Use the default map for privileged accesses.", ""),
        ]),
        "DSCSR" => ("Debug security control and status", "0xE000EE08", &[
            (16, 16, "CDS", "The halted processor is in Secure state when set.", "Security"),
            (1, 1, "SBRSEL", "Select the Secure bank when SBRSELEN is set.", "Security"),
            (0, 0, "SBRSELEN", "Override the current security state for banked debug reads.", "Security"),
        ]),
        "CFSR" => (
            "Configurable Fault Status",
            "0xE000ED28",
            &[
                (
                    0,
                    0,
                    "IACCVIOL",
                    "Instruction fetch violated memory protection.",
                    "",
                ),
                (
                    1,
                    1,
                    "DACCVIOL",
                    "Data access violated memory protection.",
                    "",
                ),
                (
                    3,
                    3,
                    "MUNSTKERR",
                    "Memory protection fault while restoring a stack frame.",
                    "",
                ),
                (
                    4,
                    4,
                    "MSTKERR",
                    "Memory protection fault while stacking registers.",
                    "",
                ),
                (
                    5,
                    5,
                    "MLSPERR",
                    "Floating-point state save violated memory protection.",
                    "FPU",
                ),
                (
                    7,
                    7,
                    "MMARVALID",
                    "MMFAR contains a valid fault address.",
                    "",
                ),
                (8, 8, "IBUSERR", "Instruction fetch failed on the bus.", ""),
                (
                    9,
                    9,
                    "PRECISERR",
                    "Synchronous data bus fault. The stacked PC identifies the instruction.",
                    "",
                ),
                (
                    10,
                    10,
                    "IMPRECISERR",
                    "Buffered write failed after the instruction retired.",
                    "",
                ),
                (11, 11, "UNSTKERR", "Bus fault while restoring a frame.", ""),
                (12, 12, "STKERR", "Bus fault while saving a frame.", ""),
                (
                    13,
                    13,
                    "LSPERR",
                    "Bus fault while preserving floating-point state.",
                    "FPU",
                ),
                (
                    15,
                    15,
                    "BFARVALID",
                    "BFAR contains a valid fault address.",
                    "",
                ),
                (16, 16, "UNDEFINSTR", "Undefined instruction.", ""),
                (
                    17,
                    17,
                    "INVSTATE",
                    "Invalid execution state. Check the stacked Thumb bit.",
                    "",
                ),
                (18, 18, "INVPC", "Invalid exception return value.", ""),
                (19, 19, "NOCP", "Coprocessor unavailable or disabled.", ""),
                (20, 20, "STKOF", "Stack limit exceeded.", "Armv8-M Mainline"),
                (24, 24, "UNALIGNED", "Trapped unaligned access.", ""),
                (25, 25, "DIVBYZERO", "Trapped division by zero.", ""),
            ],
        ),
        "HFSR" => (
            "HardFault Status",
            "0xE000ED2C",
            &[
                (
                    1,
                    1,
                    "VECTTBL",
                    "Bus fault while reading an exception vector.",
                    "",
                ),
                (
                    30,
                    30,
                    "FORCED",
                    "A configurable fault escalated to HardFault. Check CFSR.",
                    "",
                ),
                (
                    31,
                    31,
                    "DEBUGEVT",
                    "Debug event escalated to HardFault.",
                    "",
                ),
            ],
        ),
        "DFSR" => (
            "Debug Fault Status",
            "0xE000ED30",
            &[
                (0, 0, "HALTED", "Halt requested by the debugger.", ""),
                (1, 1, "BKPT", "Breakpoint triggered.", ""),
                (2, 2, "DWTTRAP", "Data Watchpoint and Trace event.", ""),
                (3, 3, "VCATCH", "Vector catch halted exception entry.", ""),
                (4, 4, "EXTERNAL", "External debug request.", ""),
            ],
        ),
        "ICSR" => (
            "Interrupt Control and State",
            "0xE000ED04",
            &[
                (0, 8, "VECTACTIVE", "Currently active exception number.", ""),
                (
                    11,
                    11,
                    "RETTOBASE",
                    "No preempted exceptions remain active.",
                    "Mainline",
                ),
                (
                    12,
                    20,
                    "VECTPENDING",
                    "Highest priority pending exception number.",
                    "",
                ),
                (
                    22,
                    22,
                    "ISRPENDING",
                    "An external interrupt is pending.",
                    "",
                ),
                (
                    23,
                    23,
                    "ISRPREEMPT",
                    "Pending exception can preempt on return from debug.",
                    "Mainline",
                ),
                (
                    24,
                    24,
                    "STTNS",
                    "SysTick targets the nonsecure state.",
                    "Security",
                ),
                (
                    25,
                    25,
                    "PENDSTCLR",
                    "Write one to clear pending SysTick.",
                    "",
                ),
                (26, 26, "PENDSTSET", "SysTick pending.", ""),
                (
                    27,
                    27,
                    "PENDSVCLR",
                    "Write one to clear pending PendSV.",
                    "",
                ),
                (28, 28, "PENDSVSET", "PendSV pending.", ""),
                (31, 31, "NMIPENDSET", "NMI pending.", ""),
            ],
        ),
        "SHCSR" => (
            "System Handler Control and State",
            "0xE000ED24",
            &[
                (0, 0, "MEMFAULTACT", "MemManage active.", "Mainline"),
                (1, 1, "BUSFAULTACT", "BusFault active.", "Mainline"),
                (2, 2, "HARDFAULTACT", "HardFault active.", "Armv8-M"),
                (3, 3, "USGFAULTACT", "UsageFault active.", "Mainline"),
                (4, 4, "SECUREFAULTACT", "SecureFault active.", "Security"),
                (5, 5, "NMIACT", "NMI active.", "Armv8-M"),
                (
                    7,
                    7,
                    "SVCALLACT",
                    "Supervisor call active.",
                    "Armv7-M / Armv8-M",
                ),
                (8, 8, "MONITORACT", "DebugMonitor active.", "Mainline"),
                (10, 10, "PENDSVACT", "PendSV active.", "Armv7-M / Armv8-M"),
                (11, 11, "SYSTICKACT", "SysTick active.", "Armv7-M / Armv8-M"),
                (12, 12, "USGFAULTPENDED", "UsageFault pending.", "Mainline"),
                (13, 13, "MEMFAULTPENDED", "MemManage pending.", "Mainline"),
                (14, 14, "BUSFAULTPENDED", "BusFault pending.", "Mainline"),
                (15, 15, "SVCALLPENDED", "Supervisor call pending.", ""),
                (16, 16, "MEMFAULTENA", "Enable MemManage.", "Mainline"),
                (17, 17, "BUSFAULTENA", "Enable BusFault.", "Mainline"),
                (18, 18, "USGFAULTENA", "Enable UsageFault.", "Mainline"),
                (19, 19, "SECUREFAULTENA", "Enable SecureFault.", "Security"),
                (
                    20,
                    20,
                    "SECUREFAULTPENDED",
                    "SecureFault pending.",
                    "Security",
                ),
                (21, 21, "HARDFAULTPENDED", "HardFault pending.", "Armv8-M"),
            ],
        ),
        "DEMCR" => (
            "Debug Exception and Monitor Control",
            "0xE000EDFC",
            &[
                (0, 0, "VC_CORERESET", "Catch reset.", ""),
                (4, 4, "VC_MMERR", "Catch MemManage.", "Mainline"),
                (5, 5, "VC_NOCPERR", "Catch coprocessor faults.", "Mainline"),
                (6, 6, "VC_CHKERR", "Catch checking faults.", "Mainline"),
                (7, 7, "VC_STATERR", "Catch invalid state.", "Mainline"),
                (8, 8, "VC_BUSERR", "Catch bus errors.", "Mainline"),
                (9, 9, "VC_INTERR", "Catch interrupt errors.", "Mainline"),
                (10, 10, "VC_HARDERR", "Catch HardFault.", ""),
                (11, 11, "VC_SFERR", "Catch SecureFault.", "Security"),
                (16, 16, "MON_EN", "Enable DebugMonitor.", "Mainline"),
                (17, 17, "MON_PEND", "DebugMonitor pending.", "Mainline"),
                (
                    18,
                    18,
                    "MON_STEP",
                    "Single-step with DebugMonitor.",
                    "Mainline",
                ),
                (19, 19, "MON_REQ", "DebugMonitor request.", "Mainline"),
                (24, 24, "TRCENA", "Enable trace and debug blocks.", ""),
            ],
        ),
        "MMFAR" => (
            "MemManage Fault Address",
            "0xE000ED34",
            &[(
                0,
                31,
                "ADDRESS",
                "Memory protection fault address when MMARVALID is set.",
                "",
            )],
        ),
        "BFAR" => (
            "BusFault Address",
            "0xE000ED38",
            &[(
                0,
                31,
                "ADDRESS",
                "Data bus fault address when BFARVALID is set.",
                "",
            )],
        ),
        "AFSR" => (
            "Auxiliary Fault Status",
            "0xE000ED3C",
            &[(
                0,
                31,
                "AUXSTATUS",
                "Implementation-defined auxiliary fault information.",
                "",
            )],
        ),
        "SFSR" => (
            "Secure Fault Status",
            "0xE000EDE4",
            &[
                (0, 0, "INVEP", "Invalid secure entry point.", ""),
                (1, 1, "INVIS", "Invalid integrity signature.", ""),
                (2, 2, "INVER", "Invalid exception return.", ""),
                (3, 3, "AUVIOL", "Attribution unit violation.", ""),
                (4, 4, "INVTRAN", "Invalid security transition.", ""),
                (5, 5, "LSPERR", "Fault during lazy state preservation.", ""),
                (
                    6,
                    6,
                    "SFARVALID",
                    "SFAR contains a valid fault address.",
                    "",
                ),
                (7, 7, "LSERR", "Lazy state error.", ""),
            ],
        ),
        "SFAR" => (
            "Secure Fault Address",
            "0xE000EDE8",
            &[(
                0,
                31,
                "ADDRESS",
                "Secure fault address when SFARVALID is set.",
                "",
            )],
        ),
        "FPCCR" => (
            "Floating-point Context Control",
            "0xE000EF34",
            &[
                (0, 0, "LSPACT", "Lazy preservation is active.", ""),
                (
                    1,
                    1,
                    "USER",
                    "User privilege level on frame allocation.",
                    "",
                ),
                (2, 2, "S", "Secure floating-point context.", "Security"),
                (3, 3, "THREAD", "Thread mode on frame allocation.", ""),
                (4, 4, "HFRDY", "HardFault ready.", ""),
                (5, 5, "MMRDY", "MemManage ready.", ""),
                (6, 6, "BFRDY", "BusFault ready.", ""),
                (7, 7, "SFRDY", "SecureFault ready.", "Security"),
                (8, 8, "MONRDY", "DebugMonitor ready.", ""),
                (
                    9,
                    9,
                    "SPLIMVIOL",
                    "Stack limit violated during lazy allocation.",
                    "Armv8-M Mainline",
                ),
                (10, 10, "UFRDY", "UsageFault ready.", "Armv8-M Mainline"),
                (
                    26,
                    26,
                    "TS",
                    "Floating-point state is treated as secure.",
                    "Security",
                ),
                (
                    27,
                    27,
                    "CLRONRETS",
                    "Secure control of clear-on-return.",
                    "Security",
                ),
                (
                    28,
                    28,
                    "CLRONRET",
                    "Clear floating-point state on exception return.",
                    "Armv8-M Mainline",
                ),
                (
                    29,
                    29,
                    "LSPENS",
                    "Secure control of lazy preservation.",
                    "Security",
                ),
                (
                    30,
                    30,
                    "LSPEN",
                    "Enable lazy floating-point state preservation.",
                    "",
                ),
                (
                    31,
                    31,
                    "ASPEN",
                    "Enable automatic floating-point state preservation.",
                    "",
                ),
            ],
        ),
        "XPSR" => (
            "Program Status Register",
            "stacked",
            &[
                (
                    0,
                    8,
                    "IPSR",
                    "Exception active when the frame was stacked.",
                    "",
                ),
                (9, 9, "ALIGN", "Stack alignment padding is present.", ""),
                (
                    10,
                    15,
                    "IT[7:2]",
                    "Upper part of the If-Then execution state.",
                    "Mainline",
                ),
                (
                    16,
                    19,
                    "GE",
                    "DSP greater-than-or-equal condition flags.",
                    "DSP",
                ),
                (
                    24,
                    24,
                    "T",
                    "Thumb execution state. A clear bit is evidence for INVSTATE.",
                    "",
                ),
                (
                    25,
                    26,
                    "IT[1:0]",
                    "Lower part of the If-Then execution state.",
                    "Mainline",
                ),
                (27, 27, "Q", "Sticky saturation flag.", "Mainline"),
                (28, 28, "V", "Overflow flag.", ""),
                (29, 29, "C", "Carry flag.", ""),
                (30, 30, "Z", "Zero flag.", ""),
                (31, 31, "N", "Negative flag.", ""),
            ],
        ),
        _ => return None,
    })
}

pub(super) fn field_value(value: u32, low: u8, high: u8) -> u32 {
    (value >> low) & (u32::MAX >> (31 - (high - low)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cfsr_uses_absolute_bit_numbers_across_three_subregisters() {
        let (_, address, fields) = register("CFSR").unwrap();
        assert_eq!(address, "0xE000ED28");
        let active = fields
            .iter()
            .filter(|(lo, hi, ..)| field_value(0x00020000, *lo, *hi) != 0)
            .map(|field| field.2)
            .collect::<Vec<_>>();
        assert_eq!(active, ["INVSTATE"]);
        assert_eq!(field_value(0x81234567, 0, 31), 0x81234567);
    }
}
