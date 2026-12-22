//! Payment Request API (`PaymentRequest`, `PaymentResponse`) with the `basic-card`
//! method. The request is validated here as the spec describes (method data,
//! amounts, ids); `show()` hands it to the window shell's payment sheet through
//! `aries-desktop-bridge::payment`. Until the window shell installs that sheet,
//! `show()` rejects with NotSupportedError and `canMakePayment()` is false:
//! no fake sheet is shown. Shipping address and shipping option negotiation
//! (`shippingaddresschange`, `shippingoptionchange`) are not supported;
//! `requestShipping` is rejected as NotSupportedError.

pub(super) const JS: &str = r####"
if (!secure || typeof global.PaymentRequest === 'function') return;
const AMOUNT = /^-?[0-9]+(\.[0-9]+)?$/;

function checkAmount(amount, what, allowNegative) {
  if (!amount || typeof amount.currency !== 'string' || typeof amount.value !== 'string') throw new TypeError(what + ' must have a currency and a value.');
  if (!AMOUNT.test(amount.value)) throw new TypeError("'" + amount.value + "' is not a valid amount format for " + what + '.');
  if (!allowNegative && amount.value.startsWith('-')) throw new TypeError(what + ' must not be negative.');
  if (!/^[A-Za-z]{3}$/.test(amount.currency)) throw new RangeError("'" + amount.currency + "' is not a valid currency code.");
}
function checkDetails(details) {
  if (!details || !details.total) throw new TypeError('details.total is required.');
  checkAmount(details.total.amount, 'total', false);
  for (const item of details.displayItems || []) checkAmount(item.amount, 'a display item', true);
}
function plain(value) { return value === undefined ? undefined : JSONx.parse(JSONx.stringify(value)); }

const PRIVATE = {};
class PaymentResponse extends EventTarget {
  #request; #fields; #completed = false;
  constructor(token, requestId, fields) {
    if (token !== PRIVATE) throw new TypeError('Illegal constructor');
    super();
    this.#request = requestId; this.#fields = fields;
  }
  get requestId() { return this.#request; }
  get methodName() { return this.#fields.methodName; }
  get details() { return this.#fields.details; }
  get shippingAddress() { return null; }
  get shippingOption() { return null; }
  get payerName() { return this.#fields.payerName || null; }
  get payerEmail() { return this.#fields.payerEmail || null; }
  get payerPhone() { return this.#fields.payerPhone || null; }
  complete(result) {
    if (this.#completed) return P.reject(new DOMEx('The response has already been completed.', 'InvalidStateError'));
    this.#completed = true;
    return P.resolve();
  }
  retry() { return P.reject(new DOMEx('retry() is not supported.', 'NotSupportedError')); }
  toJSON() {
    return { requestId: this.requestId, methodName: this.methodName, details: this.details, shippingAddress: null, shippingOption: null,
      payerName: this.payerName, payerEmail: this.payerEmail, payerPhone: this.payerPhone };
  }
}
tagged(PaymentResponse, 'PaymentResponse');

class PaymentRequest extends EventTarget {
  #id; #state = 'created'; #methods; #details; #options;
  constructor(methodData, details, options) {
    super();
    if (arguments.length < 2) throw new TypeError("Failed to construct 'PaymentRequest': 2 arguments required.");
    const list = [...methodData];
    if (list.length === 0) throw new TypeError('At least one payment method is required.');
    for (const entry of list) {
      if (!entry || typeof entry.supportedMethods !== 'string' || entry.supportedMethods === '') throw new RangeError('Invalid payment method identifier.');
    }
    checkDetails(details);
    options = options || {};
    if (options.requestShipping) throw new DOMEx('Shipping address requests are not supported.', 'NotSupportedError');
    this.#id = details.id !== undefined ? String(details.id) : (global.crypto && global.crypto.randomUUID ? global.crypto.randomUUID() : String(Date.now()));
    this.#methods = plain(list); this.#details = plain(details); this.#options = plain(options);
    this.onpaymentmethodchange = null; this.onshippingaddresschange = null; this.onshippingoptionchange = null;
  }
  get id() { return this.#id; }
  get shippingAddress() { return null; }
  get shippingOption() { return null; }
  get shippingType() { return null; }
  #supported() { return this.#methods.some((entry) => entry.supportedMethods === 'basic-card'); }
  canMakePayment() {
    if (this.#state !== 'created') return P.reject(new DOMEx('The request is not in the created state.', 'InvalidStateError'));
    return P.resolve(this.#supported() && sync('payment.can_make') === true);
  }
  hasEnrolledInstrument() { return this.canMakePayment(); }
  show(detailsPromise) {
    if (this.#state !== 'created') return P.reject(new DOMEx('The request is not in the created state.', 'InvalidStateError'));
    if (!activation()) return P.reject(new DOMEx('PaymentRequest.show() requires a user gesture.', 'NotAllowedError'));
    this.#state = 'interactive';
    const begin = detailsPromise ? P.resolve(detailsPromise).then((update) => { if (update) { checkDetails(Obj.assign({}, this.#details, update)); this.#details = Obj.assign(this.#details, plain(update)); } }) : P.resolve();
    return begin.then(() => {
      if (!this.#supported()) throw new DOMEx('The payment method is not supported. Only basic-card is available.', 'NotSupportedError');
      return run('payment.show', { methodData: this.#methods, total: this.#details.total, displayItems: this.#details.displayItems || [], options: this.#options });
    }).then((reply) => {
      this.#state = 'closed';
      return new PaymentResponse(PRIVATE, this.#id, reply);
    }, (error) => {
      this.#state = 'closed';
      throw error;
    });
  }
  abort() {
    if (this.#state !== 'interactive') return P.reject(new DOMEx('The request is not in the interactive state.', 'InvalidStateError'));
    this.#state = 'closed';
    return P.resolve();
  }
}
tagged(PaymentRequest, 'PaymentRequest');
exposeGlobal('PaymentRequest', PaymentRequest);
exposeGlobal('PaymentResponse', PaymentResponse);
"####;
