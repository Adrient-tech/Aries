use aries_protocol::automation::{
    AutomationCommand, DevToolsCallFunctionCommand, DevToolsResultOwnership,
};
use serde_json::Value;

use crate::{ClassicDevToolsCommandContext, ClassicError};

use super::parsing::{classic_script_arguments, required_string};

pub fn execute_sync_command(
    context: &ClassicDevToolsCommandContext,
    params: &Value,
) -> Result<AutomationCommand, ClassicError> {
    let script = required_string(params, "script")?;
    Ok(AutomationCommand::CallFunction(
        DevToolsCallFunctionCommand {
            context: context.command_context(),
            realm_id: None,
            world_name: None,
            object_id: None,
            this_parameter: None,
            function_declaration: format!("async function() {{\n{script}\n}}"),
            arguments: classic_script_arguments(params)?,
            await_promise: true,
            user_gesture: false,
            webdriver_bidi_file_prompt_handler: None,
            result_ownership: DevToolsResultOwnership::None,
            object_group: None,
            preserve_remote_metadata: false,
            materialize_bidi_script_result: false,
            serialization_options: None,
        },
    ))
}

pub fn execute_async_command(
    context: &ClassicDevToolsCommandContext,
    params: &Value,
) -> Result<AutomationCommand, ClassicError> {
    let script = required_string(params, "script")?;
    Ok(AutomationCommand::CallFunction(
        DevToolsCallFunctionCommand {
            context: context.command_context(),
            realm_id: None,
            world_name: None,
            object_id: None,
            this_parameter: None,
            function_declaration: format!(
                "function() {{\n\
             const __ariesUserFunction = async function() {{\n\
             {script}\n\
             }};\n\
             return new Promise((resolve, reject) => {{\n\
             const __ariesArgs = Array.prototype.slice.call(arguments);\n\
             let __ariesDone = false;\n\
             const __ariesCallback = function(value) {{\n\
             if (__ariesDone) return;\n\
             __ariesDone = true;\n\
             resolve(value);\n\
             }};\n\
             __ariesArgs.push(__ariesCallback);\n\
             try {{\n\
             const __ariesScriptResult = __ariesUserFunction.apply(this, __ariesArgs);\n\
             if (__ariesScriptResult && typeof __ariesScriptResult.then === 'function') {{\n\
             Promise.resolve(__ariesScriptResult).catch((error) => {{\n\
             if (!__ariesDone) {{\n\
             __ariesDone = true;\n\
             reject(error);\n\
             }}\n\
             }});\n\
             }}\n\
             }} catch (error) {{\n\
             if (!__ariesDone) {{\n\
             __ariesDone = true;\n\
             reject(error);\n\
             }}\n\
             }}\n\
             }});\n\
             }}"
            ),
            arguments: classic_script_arguments(params)?,
            await_promise: true,
            user_gesture: false,
            webdriver_bidi_file_prompt_handler: None,
            result_ownership: DevToolsResultOwnership::None,
            object_group: None,
            preserve_remote_metadata: false,
            materialize_bidi_script_result: false,
            serialization_options: None,
        },
    ))
}
