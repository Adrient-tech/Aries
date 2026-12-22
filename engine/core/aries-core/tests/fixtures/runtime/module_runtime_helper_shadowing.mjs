import { value } from "/assets/module-runtime-helper-shadowing-source.mjs";

window.moduleRuntimeHelperShadowOrder.push("module");

const __ariesModuleRuntime = null;

window.moduleRuntimeHelperShadowValue = value;
window.moduleRuntimeHelperShadowLexicalType = typeof __ariesModuleRuntime;
window.moduleRuntimeHelperShadowFinalOrder =
  window.moduleRuntimeHelperShadowOrder.join(",");
