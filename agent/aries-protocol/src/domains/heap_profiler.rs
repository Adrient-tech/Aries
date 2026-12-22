use crate::conn::{CdpConnection, Cmd};
use crate::domains::actions::HeapProfilerAction;
use crate::domains::command_output::CommandOutputPlan;
use crate::domains::runtime::{
    RuntimeCommandTaskStep, start_heap_profiler_inspector_command_dispatch,
    start_aries_diagnostics_command_dispatch,
};

pub(crate) fn try_start_heap_profiler_command_dispatch(
    conn: &mut CdpConnection,
    cmd: &Cmd<'_>,
) -> Option<RuntimeCommandTaskStep> {
    match cmd.parse_action::<HeapProfilerAction>() {
        Some(HeapProfilerAction::AriesDiagnostics) => {
            Some(start_aries_diagnostics_command_dispatch(conn, cmd))
        }
        Some(HeapProfilerAction::AriesResetIdleEngine) => Some(RuntimeCommandTaskStep::Complete(
            CommandOutputPlan::result(conn.aries_reset_idle_navigation_engine_for_diagnostics()),
        )),
        Some(action) => Some(start_heap_profiler_inspector_command_dispatch(
            conn, cmd, action,
        )),
        None => Some(RuntimeCommandTaskStep::Complete(CommandOutputPlan::error(
            -32601,
            "UnknownMethod",
        ))),
    }
}
