//! `change` events of `navigator.connection`. The estimate itself is read
//! by the getters in `navigator_runtime` (`aries_fetch::network_quality`).
//! A two-second check compares the estimate's revision; only when it moved
//! does it touch `navigator.connection` and fire `change`.

fn revision<'s>(
    _scope: &mut v8::PinScope<'s, '_>,
    _args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    rv.set_double(aries_fetch::network_quality::revision() as f64);
}

const SOURCE: &str = r#"(function (native, global) {
  'use strict';
  let last = native();
  const check = () => {
    const now = native();
    if (now !== last) {
      last = now;
      const connection = global.navigator && global.navigator.connection;
      if (connection) {
        const event = new global.Event('change');
        if (typeof connection.dispatchEvent === 'function') connection.dispatchEvent(event);
        else if (typeof connection.onchange === 'function') connection.onchange.call(connection, event);
      }
    }
    global.setTimeout(check, 2000);
  };
  global.setTimeout(check, 2000);
})"#;

pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
) -> anyhow::Result<()> {
    let function = v8::Function::builder(revision)
        .length(0)
        .build(scope)
        .ok_or_else(|| anyhow::anyhow!("failed to create the connection revision function"))?;
    super::webcodecs::run_script_installer(scope, global, SOURCE, function.into(), "network_information")
}
