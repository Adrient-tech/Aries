var Yo=Object.defineProperty;var Y=(t,e)=>{for(var o in e)Yo(t,o,{get:e[o],enumerable:!0})};var Yt={};Y(Yt,{ControlButton:()=>ce,DEFAULT_VIEW:()=>Kt});import*as Wt from"../../ui/legacy/legacy.js";import*as rt from"../../ui/lit/lit.js";var Ht=`*{margin:0;padding:0;box-sizing:border-box;font-size:inherit}.control{background:none;border:none;display:flex;flex-direction:column;align-items:center}.control[disabled]{filter:grayscale(100%);cursor:auto}.icon{display:flex;width:var(--sys-size-14);height:var(--sys-size-14);border-radius:var(--sys-shape-corner-full);background:var(--sys-color-error-bright);margin-bottom:var(--sys-size-5);position:relative;transition:background 200ms;place-content:center center;align-items:center}.icon::before{--override-white:#fff;box-sizing:border-box;content:"";display:block;width:var(--sys-size-7);height:var(--sys-size-7);border:var(--sys-size-1) solid var(--override-white);position:absolute;top:50%;left:50%;transform:translate(-50%,-50%);background-color:var(--override-white)}.icon.square::before{border-radius:0}.icon.circle::before{border-radius:var(--sys-shape-corner-full)}.icon:hover{background:color-mix(in srgb,var(--sys-color-error-bright),var(--sys-color-state-hover-on-prominent) 10%)}.icon:active{background:color-mix(in srgb,var(--sys-color-error-bright),var(--sys-color-state-ripple-neutral-on-prominent) 16%)}.control[disabled] .icon:hover{background:var(--sys-color-error)}.label{font-size:var(--sys-typescale-body4-size);line-height:var(--sys-typescale-body4-line-height);text-align:center;letter-spacing:0.02em;color:var(--sys-color-on-surface)}
/*# sourceURL=${import.meta.resolve("./controlButton.css")} */`;var{html:Xo}=rt,Kt=(t,e,o)=>{let{label:r,shape:i,disabled:s,onClick:n}=t;rt.render(Xo`
    <style>${Ht}</style>
    <button
        @click=${g=>{s?(g.stopPropagation(),g.preventDefault()):n(g)}}
        .disabled=${s}
        class="control">
      <div class="icon ${i}"></div>
      <div class="label">${r}</div>
    </button>
  `,o,{container:{attributes:{classes:"flex-none"}}})},ce=class extends Wt.Widget.Widget{#t="";#e="square";#r=!1;#i=()=>{};#o;constructor(e,o){super(e,{useShadowDom:"pure"}),this.#o=o||Kt}set label(e){this.#t=e,this.requestUpdate()}set shape(e){this.#e=e,this.requestUpdate()}set disabled(e){this.#r=e,this.requestUpdate()}set onClick(e){this.#i=e,this.requestUpdate()}performUpdate(){this.#o({label:this.#t,shape:this.#e,disabled:this.#r,onClick:this.#i},{},this.contentElement)}};var Qt={};Y(Qt,{CreateRecordingView:()=>ve,DEFAULT_VIEW:()=>Jt});import"../../ui/kit/kit.js";import*as at from"../../core/i18n/i18n.js";import*as _e from"../../models/badges/badges.js";import*as st from"../../ui/components/buttons/buttons.js";import*as je from"../../ui/components/input/input.js";import*as lt from"../../ui/legacy/legacy.js";import*as dt from"../../ui/lit/lit.js";import*as X from"../../ui/visual_logging/visual_logging.js";var Xt=`*{margin:0;padding:0;outline:none;box-sizing:border-box;font-size:inherit}.wrapper{padding:var(--sys-size-11);flex:1}h1{font-size:var(--sys-typescale-headline3-size);line-height:var(--sys-typescale-headline3-line-height);letter-spacing:0.02em;color:var(--sys-color-on-surface);margin:0;font-weight:normal}.row-label{font-weight:500;font-size:var(--sys-typescale-body5-size);line-height:var(--sys-typescale-body5-line-height);letter-spacing:0.8px;text-transform:uppercase;color:var(--sys-color-secondary);margin-bottom:var(--sys-size-5);margin-top:var(--sys-size-13);display:flex;align-items:center;gap:3px}.footer{display:flex;justify-content:center;border-top:var(--sys-size-1) solid var(--sys-color-divider);padding:var(--sys-size-6);background:var(--sys-color-cdt-base-container)}.controls{display:flex}.error{margin:var(--sys-size-8) 0 0;padding:var(--sys-size-5);background:var(--sys-color-error-container);color:var(--sys-color-error)}.row-label .link:focus-visible{outline:var(--sys-color-state-focus-ring) auto var(--sys-size-1)}.header-wrapper{display:flex;align-items:baseline;justify-content:space-between}.checkbox-label{display:inline-flex;align-items:center;overflow:hidden;text-overflow:ellipsis;gap:var(--sys-size-3);line-height:1.1;padding:var(--sys-size-3)}.checkbox-container{display:flex;flex-flow:row wrap;gap:10px}input[type="checkbox"]:focus-visible{outline:var(--sys-color-state-focus-ring) auto var(--sys-size-1)}devtools-icon[name="help"]{width:var(--sys-size-8);height:var(--sys-size-8)}
/*# sourceURL=${import.meta.resolve("./createRecordingView.css")} */`;import*as V from"./models/models.js";import*as nt from"./recorder-actions/recorder-actions.js";var{html:it,Directives:{ref:Jo,createRef:Qo,repeat:Zo}}=dt,$={recordingName:"Recording name",startRecording:"Start recording",createRecording:"Create a new recording",recordingNameIsRequired:"Recording name is required",selectorAttribute:"Selector attribute",cancelRecording:"Cancel recording",selectorTypeCSS:"CSS",selectorTypePierce:"Pierce",selectorTypeARIA:"ARIA",selectorTypeText:"Text",selectorTypeXPath:"XPath",selectorTypes:"Selector types to record",includeNecessarySelectors:"You must choose CSS, Pierce, or XPath as one of your options. Only these selectors are guaranteed to be recorded since ARIA and text selectors may not be unique.",learnMore:"Learn more"},er=at.i18n.registerUIStrings("panels/recorder/CreateRecordingView.ts",$),O=at.i18n.getLocalizedString.bind(void 0,er),{widget:tr}=lt.Widget,Jt=(t,e,o)=>{let{name:r,selectorAttribute:i,selectorTypes:s,error:n,onUpdate:l,onRecordingStarted:g,onRecordingCancelled:v,onErrorReset:a}=t,w=Qo(),c=p=>{n&&a(),p.key==="Enter"&&(g(),p.stopPropagation(),p.preventDefault())};e.focusInput=()=>{w.value?.focus()};let d=new Map([[V.Schema.SelectorType.ARIA,O($.selectorTypeARIA)],[V.Schema.SelectorType.CSS,O($.selectorTypeCSS)],[V.Schema.SelectorType.Text,O($.selectorTypeText)],[V.Schema.SelectorType.XPath,O($.selectorTypeXPath)],[V.Schema.SelectorType.Pierce,O($.selectorTypePierce)]]);dt.render(it`
      <style>${Xt}</style>
      <style>${je.textInputStyles}</style>
      <style>${je.checkboxStyles}</style>
      <div class="wrapper" jslog=${X.section("create-recording-view")}>
        <div class="header-wrapper">
          <h1>${O($.createRecording)}</h1>
          <devtools-button
            title=${O($.cancelRecording)}
            jslog=${X.close().track({click:!0})}
            .data=${{variant:st.Button.Variant.ICON,size:st.Button.Size.SMALL,iconName:"cross"}}
            @click=${v}
          ></devtools-button>
        </div>
        <label class="row-label" for="user-flow-name">${O($.recordingName)}</label>
        <input
          value=${r}
          @focus=${()=>w.value?.select()}
          @keydown=${c}
          jslog=${X.textField("user-flow-name").track({change:!0})}
          class="devtools-text-input"
          id="user-flow-name"
          ${Jo(w)}
          @input=${p=>l({name:p.target.value.trim()})}
        />
        <label class="row-label" for="selector-attribute">
          <span>${O($.selectorAttribute)}</span>
          <devtools-link
            class="link" href="https://g.co/devtools/recorder#selector"
            title=${O($.learnMore)}
            .jslogContext=${"recorder-selector-help"}>
            <devtools-icon name="help">
            </devtools-icon>
          </devtools-link>
        </label>
        <input
          value=${i}
          placeholder="data-testid"
          @keydown=${c}
          jslog=${X.textField("selector-attribute").track({change:!0})}
          class="devtools-text-input"
          id="selector-attribute"
          @input=${p=>l({selectorAttribute:p.target.value.trim()})}
        />
        <label class="row-label">
          <span>${O($.selectorTypes)}</span>
          <devtools-link
            class="link" href="https://g.co/devtools/recorder#selector"
            title=${O($.learnMore)}
            .jslogContext=${"recorder-selector-help"}>
            <devtools-icon name="help">
            </devtools-icon>
          </devtools-link>
        </label>
        <div class="checkbox-container">
          ${Zo(s,p=>it`
              <label class="checkbox-label selector-type">
                <input
                  @keydown=${c}
                  .value=${p.selectorType}
                  jslog=${X.toggle().track({click:!0}).context(`selector-${p.selectorType}`)}
                  ?checked=${p.checked}
                  type="checkbox"
                  @change=${U=>l({selectorType:p.selectorType,checked:U.target.checked})}
                />
                ${d.get(p.selectorType)||p.selectorType}
              </label>
            `)}
        </div>
        ${n&&it` <div class="error" role="alert"> ${n.message} </div>`}
      </div>
      <div class="footer">
        <div class="controls">
          <devtools-widget
            class="control-button"
            ${tr(ce,{label:O($.startRecording),shape:"circle",onClick:g})}
            jslog=${X.action(nt.RecorderActions.START_RECORDING).track({click:!0})}
            title=${V.Tooltip.getTooltipForActions(O($.startRecording),nt.RecorderActions.START_RECORDING)}
          ></devtools-widget>
        </div>
      </div>
    `,o)},ve=class extends lt.Widget.Widget{#t;#e="";#r="";#i=[];#o;#s={};#n;onRecordingStarted=()=>{};onRecordingCancelled=()=>{};set recorderSettings(e){this.#n=e,this.#e=this.#n.defaultTitle,this.#r=this.#n.selectorAttribute,this.#i=Object.values(V.Schema.SelectorType).map(o=>({selectorType:o,checked:this.#n?.getSelectorByType(o)??!0})),this.requestUpdate()}constructor(e,o){super(e,{useShadowDom:!0}),this.#o=o||Jt}wasShown(){super.wasShown(),this.requestUpdate(),this.updateComplete.then(()=>this.#s.focusInput?.())}startRecording(){if(!this.#n)throw new Error("settings not set");if(!this.#e.trim()){this.#t=new Error(O($.recordingNameIsRequired)),this.requestUpdate();return}let e=this.#i.filter(r=>r.checked).map(r=>r.selectorType);if(!e.includes(V.Schema.SelectorType.CSS)&&!e.includes(V.Schema.SelectorType.XPath)&&!e.includes(V.Schema.SelectorType.Pierce)){this.#t=new Error(O($.includeNecessarySelectors)),this.requestUpdate();return}for(let r of Object.values(V.Schema.SelectorType))this.#n.setSelectorByType(r,e.includes(r));let o=this.#r.trim();o&&(this.#n.selectorAttribute=o),this.onRecordingStarted({name:this.#e,selectorTypesToRecord:e,selectorAttribute:this.#r?this.#r:void 0}),_e.UserBadges.instance().recordAction(_e.BadgeAction.RECORDER_RECORDING_STARTED)}performUpdate(){this.#o({name:this.#e,selectorAttribute:this.#r,selectorTypes:this.#i,error:this.#t,onRecordingCancelled:this.onRecordingCancelled,onUpdate:e=>{"name"in e?this.#e=e.name:"selectorAttribute"in e?this.#r=e.selectorAttribute:this.#i=this.#i.map(o=>o.selectorType===e.selectorType?{...o,checked:e.checked}:o),this.requestUpdate()},onRecordingStarted:()=>{this.startRecording()},onErrorReset:()=>{this.#t=void 0,this.requestUpdate()}},this.#s,this.contentElement)}};var ct={};Y(ct,{RecordingStateChangedEvent:()=>fe,ReplayFinishedEvent:()=>me,SetRecordingFinishedEvent:()=>Ae});var me=class t extends Event{static eventName="replayfinished";constructor(){super(t.eventName,{bubbles:!0,composed:!0})}},Ae=class t extends Event{static eventName="setrecordingfinished";constructor(){super(t.eventName,{bubbles:!0,composed:!0})}},fe=class t extends Event{constructor(o){super(t.eventName,{bubbles:!0,composed:!0});this.recording=o}recording;static eventName="recordingstatechanged"};var Wo={};Y(Wo,{ActionDelegate:()=>jt,DEFAULT_VIEW:()=>Ho,Pages:()=>qo,RecorderPanel:()=>Fe});import"../../ui/kit/kit.js";import*as Z from"../../core/common/common.js";import*as x from"../../core/host/host.js";import*as Gt from"../../core/i18n/i18n.js";import*as Vo from"../../core/platform/platform.js";import*as Ft from"../../core/root/root.js";import*as j from"../../core/sdk/sdk.js";import*as zo from"../../models/bindings/bindings.js";import*as Fo from"../../models/emulation/emulation.js";import*as oe from"../../models/extensions/extensions.js";import*as _o from"../../services/tracing/tracing.js";import*as de from"../../ui/components/buttons/buttons.js";import*as jo from"../../ui/components/dialogs/dialogs.js";import*as C from"../../ui/legacy/legacy.js";import{Directives as Ur,html as te,render as Nr}from"../../ui/lit/lit.js";import*as K from"../../ui/visual_logging/visual_logging.js";import*as G from"./converters/converters.js";import*as _t from"./extensions/extensions.js";import*as u from"./models/models.js";import*as D from"./recorder-actions/recorder-actions.js";var Zt=`*{margin:0;padding:0;box-sizing:border-box;font-size:inherit}*:focus,
*:focus-visible{outline:none}:host{overflow-x:auto}:host,
devtools-create-recording-view{display:flex;flex-direction:column;flex:1;min-height:0}.wrapper{display:flex;flex-direction:column;height:100%}.header{background-color:var(--sys-color-cdt-base-container);display:flex;flex-flow:row wrap;align-items:center;border-bottom:var(--sys-size-1) solid var(--sys-color-divider);padding:0 5px;gap:3px;flex-shrink:0}.separator{background-color:var(--sys-color-divider);width:var(--sys-size-1);height:17px;margin:0}select{appearance:none;user-select:none;border:none;border-radius:var(--sys-shape-corner-extra-small);height:var(--sys-size-9);max-width:140px;min-width:140px;padding:0 var(--sys-size-6) 0 var(--sys-size-5);position:relative;color:var(--sys-color-on-surface);background-color:transparent;text-overflow:ellipsis;background-image:var(--combobox-dropdown-arrow);background-position:right center;background-repeat:no-repeat;&:hover{background-color:var(--sys-color-state-hover-on-subtle)}&:active{background-color:var(--sys-color-state-ripple-neutral-on-subtle)}&:hover:active{background:var(--combobox-dropdown-arrow),linear-gradient(var(--sys-color-state-hover-on-subtle),var(--sys-color-state-hover-on-subtle)),linear-gradient(var(--sys-color-state-ripple-neutral-on-subtle),var(--sys-color-state-ripple-neutral-on-subtle));background-position:right center;background-repeat:no-repeat}&:disabled{pointer-events:none;color:var(--sys-color-state-disabled);background-color:var(--sys-color-state-disabled-container)}&:focus-visible{outline:var(--sys-size-2) solid var(--sys-color-state-focus-ring)}}select option{background-color:var(--sys-color-cdt-base-container);color:var(--sys-color-on-surface)}devtools-menu{width:0;height:0;position:absolute}devtools-recording-list-view{overflow:auto}.error{color:var(--sys-color-error);border:var(--sys-size-1) solid var(--sys-color-error);background-color:var(--sys-color-error-container);padding:var(--sys-size-3)}.feedback{margin-left:auto;margin-right:var(--sys-size-3)}.feedback .devtools-link{letter-spacing:0.03em;text-decoration-line:underline;font-size:var(--sys-typescale-body4-size);line-height:var(--sys-typescale-body4-line-height);color:var(--sys-color-primary);outline-offset:3px}.feedback .devtools-link:focus-visible,
.empty-state-description .devtools-link:focus-visible{outline:-webkit-focus-ring-color auto var(--sys-size-1)}.empty-state{margin:var(--sys-size-5);display:flex;flex-grow:1;justify-content:center;align-items:center;flex-direction:column;text-align:center;min-height:fit-content;min-width:fit-content;> *{max-width:var(--sys-size-29)}.empty-state-header{font:var(--sys-typescale-headline5);margin-bottom:var(--sys-size-3)}.empty-state-description{font:var(--sys-typescale-body4-regular);color:var(--sys-color-on-surface-subtle);> devtools-link{white-space:nowrap;margin-left:var(--sys-size-3);cursor:pointer;text-decoration:underline;color:var(--sys-color-primary);outline-offset:var(--sys-size-2)}}> devtools-button{margin-top:var(--sys-size-7)}}
/*# sourceURL=${import.meta.resolve("./recorderPanel.css")} */`;var no={};Y(no,{DEFAULT_VIEW:()=>so,RecordingListView:()=>Ie});import"../../ui/kit/kit.js";import*as gt from"../../core/i18n/i18n.js";import*as Ge from"../../ui/components/buttons/buttons.js";import*as to from"../../ui/legacy/legacy.js";import*as ut from"../../ui/lit/lit.js";import*as oo from"../../ui/visual_logging/visual_logging.js";import*as ro from"./models/models.js";import*as io from"./recorder-actions/recorder-actions.js";var eo=`@scope to (devtools-widget > *){*{margin:0;padding:0;box-sizing:border-box;font-size:inherit}*:focus,
  *:focus-visible{outline:none}.wrapper{padding:var(--sys-size-11)}.header{display:flex;justify-content:space-between;align-items:center;flex-wrap:wrap;gap:10px}h1{font-size:var(--sys-typescale-body1-size);line-height:19px;color:var(--sys-color-on-surface);font-weight:normal}.icon,
  .icon devtools-icon{width:var(--sys-size-9);height:var(--sys-size-9);color:var(--sys-color-primary)}.table{margin-top:35px}.title{font-size:var(--sys-typescale-body3-size);color:var(--sys-color-on-surface);margin-left:10px;flex:1;overflow-x:hidden;white-space:nowrap;text-overflow:ellipsis}.row{display:flex;align-items:center;padding-right:5px;height:var(--sys-size-12);border-bottom:var(--sys-size-1) solid var(--sys-color-divider)}.row:focus-within,
  .row:hover{background-color:var(--sys-color-state-hover-on-subtle)}.row:last-child{border-bottom:none}.actions{display:flex;align-items:center}.actions button{border:none;background-color:transparent;width:var(--sys-size-11);height:var(--sys-size-11);border-radius:var(--sys-shape-corner-full)}.actions .divider{width:var(--sys-size-1);height:17px;background-color:var(--sys-color-divider);margin:0 var(--sys-size-4)}}
/*# sourceURL=${import.meta.resolve("./recordingListView.css")} */`;var{html:pt}=ut,pe={savedRecordings:"Saved recordings",createRecording:"Create a new recording",playRecording:"Play recording",deleteRecording:"Delete recording",openRecording:"Open recording"},or=gt.i18n.registerUIStrings("panels/recorder/RecordingListView.ts",pe),ye=gt.i18n.getLocalizedString.bind(void 0,or),so=(t,e,o)=>{let{recordings:r,replayAllowed:i,onCreateClick:s,onDeleteClick:n,onOpenClick:l,onPlayRecordingClick:g,onKeyDown:v}=t;ut.render(pt`
      <style>${eo}</style>
      <div class="wrapper">
        <div class="header">
          <h1>${ye(pe.savedRecordings)}</h1>
          <devtools-button
            .variant=${Ge.Button.Variant.PRIMARY}
            @click=${s}
            title=${ro.Tooltip.getTooltipForActions(ye(pe.createRecording),io.RecorderActions.CREATE_RECORDING)}
            .jslogContext=${"create-recording"}
          >
            ${ye(pe.createRecording)}
          </devtools-button>
        </div>
        <div class="table">
          ${r.map(a=>pt`
                <div
                  role="button"
                  tabindex="0"
                  aria-label=${ye(pe.openRecording)}
                  class="row"
                  @keydown=${w=>v(a.storageName,w)}
                  @click=${w=>l(a.storageName,w)}
                  jslog=${oo.item().track({click:!0,resize:!0}).context("recording")}>
                  <div class="icon">
                    <devtools-icon name="flow">
                    </devtools-icon>
                  </div>
                  <div class="title">${a.name}</div>
                  <div class="actions">
                    ${i?pt`
                              <devtools-button
                                title=${ye(pe.playRecording)}
                                .data=${{variant:Ge.Button.Variant.ICON,iconName:"play",jslogContext:"play-recording"}}
                                @click=${w=>g(a.storageName,w)}
                                @keydown=${w=>w.stopPropagation()}
                              ></devtools-button>
                              <div class="divider"></div>`:""}
                    <devtools-button
                      class="delete-recording-button"
                      title=${ye(pe.deleteRecording)}
                      .data=${{variant:Ge.Button.Variant.ICON,iconName:"bin",jslogContext:"delete-recording"}}
                      @click=${w=>n(a.storageName,w)}
                      @keydown=${w=>w.stopPropagation()}
                    ></devtools-button>
                  </div>
                </div>
              `)}
        </div>
      </div>
    `,o)},Ie=class extends to.Widget.Widget{#t=[];#e=!0;#r;onCreateRecording;onDeleteRecording;onOpenRecording;onPlayRecording;constructor(e,o){super(e,{useShadowDom:!0}),this.#r=o||so}set recordings(e){this.#t=e,this.performUpdate()}set replayAllowed(e){this.#e=e,this.performUpdate()}#i(){this.onCreateRecording?.()}#o(e,o){o.stopPropagation(),this.onDeleteRecording?.(e)}#s(e,o){o.stopPropagation(),this.onOpenRecording?.(e)}#n(e,o){o.stopPropagation(),this.onPlayRecording?.(e)}#l(e,o){o.key==="Enter"&&this.#s(e,o)}performUpdate(){this.#r({recordings:this.#t,replayAllowed:this.#e,onCreateClick:this.#i.bind(this),onDeleteClick:this.#o.bind(this),onOpenClick:this.#s.bind(this),onPlayRecordingClick:this.#n.bind(this),onKeyDown:this.#l.bind(this)},{},this.contentElement)}wasShown(){super.wasShown(),this.performUpdate()}};var Bo={};Y(Bo,{DEFAULT_VIEW:()=>No,RecordingView:()=>Pe,TargetPanel:()=>Nt});import"../../ui/kit/kit.js";import*as tt from"../../core/host/host.js";import*as Ce from"../../core/i18n/i18n.js";import*as Ut from"../../core/platform/platform.js";import*as Q from"../../core/sdk/sdk.js";import*as Te from"../../third_party/codemirror.next/codemirror.next.js";import*as ae from"../../ui/components/buttons/buttons.js";import*as Do from"../../ui/components/code_highlighter/code_highlighter.js";import*as Oo from"../../ui/components/dialogs/dialogs.js";import*as Uo from"../../ui/components/input/input.js";import*as ot from"../../ui/components/text_editor/text_editor.js";import*as le from"../../ui/legacy/legacy.js";import*as I from"../../ui/lit/lit.js";import*as E from"../../ui/visual_logging/visual_logging.js";import*as mt from"../../core/i18n/i18n.js";import*as ht from"../../ui/components/buttons/buttons.js";import*as co from"../../ui/legacy/legacy.js";import*as ft from"../../ui/lit/lit.js";import*as He from"../../ui/visual_logging/visual_logging.js";import*as qe from"./extensions/extensions.js";var ao=`*{margin:0;padding:0;outline:none;box-sizing:border-box;font-size:inherit}.extension-view{display:flex;flex-direction:column;height:100%}main{flex:1}iframe{border:none;height:100%;width:100%}header{display:flex;padding:3px var(--sys-size-5);justify-content:space-between;border-bottom:var(--sys-size-1) solid var(--sys-color-divider)}header > div{align-self:center}.icon{display:block;width:var(--sys-size-8);height:var(--sys-size-8);color:var(--sys-color-secondary)}.title{display:flex;flex-direction:row;gap:var(--sys-size-4);color:var(--sys-color-secondary);align-items:center;font-weight:500}
/*# sourceURL=${import.meta.resolve("./extensionView.css")} */`;var{html:rr}=ft,vt={closeView:"Close",extension:"Content provided by a browser extension"},ir=mt.i18n.registerUIStrings("panels/recorder/ExtensionView.ts",vt),lo=mt.i18n.getLocalizedString.bind(void 0,ir),sr=(t,e,o)=>{let{descriptor:r,iframe:i}=t;ft.render(rr`
      <style>${ao}</style>
      <div class="extension-view">
        <header>
          <div class="title">
            <devtools-icon
              class="icon"
              title=${lo(vt.extension)}
              name="extension">
            </devtools-icon>
            ${r.title}
          </div>
          <devtools-button
            title=${lo(vt.closeView)}
            jslog=${He.close().track({click:!0})}
            .data=${{variant:ht.Button.Variant.ICON,size:ht.Button.Size.SMALL,iconName:"cross"}}
            @click=${e.closeView}
          ></devtools-button>
        </header>
        <main>
          ${i}
        </main>
    </div>
  `,o,{container:{attributes:{jslog:He.section("extension-view")}}})},$e=class extends co.Widget.VBox{#t;#e;#r;#i={closeView:()=>{this.#r?.()}};set onClose(e){this.#r=e}constructor(e,o=sr){super(e,{useShadowDom:!0}),this.#e=o}get descriptor(){return this.#t}set descriptor(e){this.#t=e,e&&qe.ExtensionManager.ExtensionManager.instance().getView(e.id).show(),this.requestUpdate()}willHide(){super.willHide(),this.#t&&qe.ExtensionManager.ExtensionManager.instance().getView(this.#t.id).hide()}performUpdate(){if(!this.#t)return;let e=qe.ExtensionManager.ExtensionManager.instance().getView(this.#t.id).frame();this.#e({descriptor:this.#t,iframe:e},this.#i,this.contentElement)}};import*as _ from"./models/models.js";import*as ke from"./recorder-actions/recorder-actions.js";var po=`@scope to (devtools-widget > *){*{padding:0;margin:0;box-sizing:border-box;font-size:inherit}.wrapper{display:flex;flex-direction:row;flex:1;height:100%}.main{overflow:hidden;display:flex;flex-direction:column;flex:1}.sections{min-height:0;background-color:var(--sys-color-cdt-base-container);z-index:0;position:relative;container:sections/inline-size}.section{display:flex;padding:0 var(--sys-size-8);gap:var(--sys-size-5);position:relative}.section::after{content:'';border-bottom:var(--sys-size-1) solid var(--sys-color-divider);position:absolute;left:0;right:0;bottom:0;z-index:-1}.section:last-child::after{content:none}.screenshot-wrapper{flex:0 0 var(--sys-size-19);padding-top:var(--sys-size-13);z-index:2}@container sections (max-width: 400px){.screenshot-wrapper{display:none}}.screenshot{object-fit:cover;object-position:top center;max-width:100%;width:200px;height:auto;border:var(--sys-size-1) solid var(--sys-color-divider);border-radius:1px}.content{flex:1;min-width:0}.steps{flex:1;position:relative;align-self:flex-start;overflow:visible}.step{position:relative;padding-left:var(--sys-size-14);margin:var(--sys-size-8) 0}.step .action{font-size:var(--sys-typescale-body3-size);line-height:var(--sys-typescale-body4-line-height);letter-spacing:0.03em}.recording{color:var(--sys-color-primary);font-style:italic;margin-top:var(--sys-size-5);margin-bottom:0}.add-assertion-button{margin-top:var(--sys-size-5)}.details{max-width:var(--sys-size-28);display:flex;flex-direction:column;align-items:flex-end}.url{font-size:var(--sys-typescale-body4-size);line-height:var(--sys-typescale-body4-line-height);letter-spacing:0.03em;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;color:var(--sys-color-secondary);max-width:100%;margin-bottom:var(--sys-size-8)}.header{flex-shrink:0;align-items:center;border-bottom:var(--sys-size-1) solid var(--sys-color-divider);display:flex;flex-wrap:wrap;gap:10px;justify-content:space-between;padding:var(--sys-size-8)}.header-title-wrapper{max-width:100%}.header-title{align-items:center;display:flex;flex:1;max-width:100%}.header-title::before{content:'';min-width:var(--sys-size-6);height:var(--sys-size-6);display:inline-block;background:var(--sys-color-primary);border-radius:50%;margin-right:7px}#title-input{font-family:inherit;field-sizing:content;font-size:var(--sys-typescale-headline3-size);line-height:22px;letter-spacing:0.02em;padding:var(--sys-size-1) var(--sys-size-3);border:var(--sys-size-1) solid transparent;border-radius:1px;word-break:break-all}#title-input:hover,
  #title-input:focus-visible{border-color:var(--input-outline)}#title-input.has-error{border-color:var(--sys-color-error)}#title-input.disabled{color:var(--sys-color-state-disabled)}.title-input-error-text{margin-top:var(--sys-size-3);margin-left:19px;color:var(--sys-color-error)}.title-button-bar{flex-shrink:0;padding-left:var(--sys-size-2);display:flex}#title-input:focus + .title-button-bar{display:none}.settings-row{padding:var(--sys-size-8) var(--sys-size-12);border-bottom:var(--sys-size-1) solid var(--sys-color-divider);display:flex;flex-flow:row wrap;justify-content:space-between}.settings-title{font-size:var(--sys-typescale-body2-size);line-height:var(--sys-typescale-body1-line-height);letter-spacing:0.03em;color:var(--sys-color-on-surface);display:flex;align-items:center;align-content:center;gap:5px;width:fit-content}.settings-title:focus-visible{outline:var(--sys-size-2) solid var(--sys-color-state-focus-ring);outline-offset:var(--sys-size-2)}.settings{margin-top:var(--sys-size-3);display:flex;flex-wrap:wrap;font-size:var(--sys-typescale-body4-size);line-height:var(--sys-typescale-body2-line-height);letter-spacing:0.03em;color:var(--sys-color-on-surface-subtle)}.settings.expanded{gap:10px}.settings .separator{width:var(--sys-size-1);height:var(--sys-size-9);background-color:var(--sys-color-divider);margin:0 5px}.actions{display:flex;align-items:center;flex-wrap:wrap;gap:var(--sys-size-6)}.actions .separator{width:var(--sys-size-1);height:var(--sys-size-11);background-color:var(--sys-color-divider)}.is-recording .header-title::before{background:var(--sys-color-error-bright)}.footer{display:flex;justify-content:center;border-top:var(--sys-size-1) solid var(--sys-color-divider);padding:var(--sys-size-6);background:var(--sys-color-cdt-base-container);z-index:1}.controls{align-items:center;display:flex;justify-content:center;position:relative;width:100%}.chevron{width:var(--sys-size-7);height:var(--sys-size-7);transform:rotate(-90deg);color:var(--sys-color-on-surface)}.expanded .chevron{transform:rotate(0)}.editable-setting{display:flex;flex-direction:row;gap:var(--sys-size-6);align-items:center}.editable-setting .devtools-text-input{width:fit-content;height:var(--sys-size-9)}.wrapping-label{display:inline-flex;align-items:center;gap:var(--sys-size-6)}.text-editor{height:100%;overflow:auto}.section-toolbar{display:flex;align-items:center;padding:3px 5px;justify-content:space-between;gap:3px}.section-toolbar > devtools-select-menu{height:var(--sys-size-11);min-width:50px}.sections .section-toolbar{justify-content:flex-end}devtools-split-view{flex:1 1 0%;min-height:0}[slot='main']{overflow:hidden auto}[slot='sidebar']{display:flex;flex-direction:column;overflow:auto;height:100%;width:100%}[slot='sidebar'] .section-toolbar{border-bottom:var(--sys-size-1) solid var(--sys-color-divider)}.recorder-extension-view{flex:1}}
/*# sourceURL=${import.meta.resolve("./recordingView.css")} */`;var fo={};Y(fo,{DEFAULT_VIEW:()=>mo,ReplaySection:()=>Le});import*as yt from"../../core/i18n/i18n.js";import*as ho from"../../core/platform/platform.js";import*as vo from"../../ui/components/buttons/buttons.js";import*as Ye from"../../ui/legacy/legacy.js";import*as De from"../../ui/lit/lit.js";import*as Se from"../../ui/visual_logging/visual_logging.js";import*as z from"./models/models.js";import*as St from"./recorder-actions/recorder-actions.js";var go=`.select-button{display:flex;gap:var(--sys-size-6)}.groups-label{display:inline-block;padding:0 var(--sys-size-4) var(--sys-size-4) 0}.select-button devtools-button{position:relative}
/*# sourceURL=${import.meta.resolve("./replaySection.css")} */`;var{html:We,Directives:{ifDefined:nr,repeat:uo}}=De,q={Replay:"Replay",ReplayNormalButtonLabel:"Normal speed",ReplayNormalItemLabel:"Normal (Default)",ReplaySlowButtonLabel:"Slow speed",ReplaySlowItemLabel:"Slow",ReplayVerySlowButtonLabel:"Very slow speed",ReplayVerySlowItemLabel:"Very slow",ReplayExtremelySlowButtonLabel:"Extremely slow speed",ReplayExtremelySlowItemLabel:"Extremely slow",speedGroup:"Speed",extensionGroup:"Extensions"},ar=yt.i18n.registerUIStrings("panels/recorder/ReplaySection.ts",q),J=yt.i18n.getLocalizedString.bind(void 0,ar),Ke="extension";function lr(t){return t===z.RecordingPlayer.PlayRecordingSpeed.NORMAL||t===z.RecordingPlayer.PlayRecordingSpeed.SLOW||t===z.RecordingPlayer.PlayRecordingSpeed.VERY_SLOW||t===z.RecordingPlayer.PlayRecordingSpeed.EXTREMELY_SLOW}var mo=(t,e,o)=>{let{disabled:r,groups:i,selectedItem:s,actionTitle:n,onButtonClick:l,onItemSelected:g}=t,v=vo.Button.Variant.PRIMARY,a=c=>{c.stopPropagation(),l()},w=c=>{c.target instanceof HTMLSelectElement&&g(c.target.value)};De.render(We`
      <style>
        ${Ye.inspectorCommonStyles}
      </style>
      <style>
        ${go}
      </style>
      <div
        class="select-button"
        title=${nr(n)}
      >
        <label>
          ${i.length>1?We`
                <div
                  class="groups-label"
                  >${i.map(c=>c.name).join(" & ")}</div>`:De.nothing}
          <select
            class="primary"
            ?disabled=${r}
            jslog=${Se.dropDown("network-conditions").track({change:!0})}
            @change=${w}
          >
            ${uo(i,c=>c.name,c=>We`
                <optgroup label=${c.name}>
                  ${uo(c.items,d=>d.value,d=>{let p=d.value===s.value;return We`
                      <option
                        .title=${d.label()}
                        value=${d.value}
                        ?selected=${p}
                        jslog=${Se.item(ho.StringUtilities.toKebabCase(d.value)).track({click:!0})}
                      >
                        ${p&&d.buttonLabel?d.buttonLabel():d.label()}
                      </option>
                    `})}
                </optgroup>
              `)}
          </select>
        </label>
        <devtools-button
          .disabled=${r}
          .variant=${v}
          .iconName=${s.buttonIconName}
          @click=${a}
          jslog=${Se.action(St.RecorderActions.REPLAY_RECORDING).track({click:!0})}
        >
          ${J(q.Replay)}
        </devtools-button>
      </div>`,o)},Le=class extends Ye.Widget.Widget{onStartReplay;#t=!1;#e;#r=[];#i;#o=[];constructor(e,o){super(e,{useShadowDom:!0}),this.#i=o||mo,this.#o=this.#s()}set settings(e){this.#e=e,this.performUpdate()}set replayExtensions(e){this.#r=e,this.#o=this.#s(),this.performUpdate()}get disabled(){return this.#t}set disabled(e){this.#t=e,this.performUpdate()}wasShown(){super.wasShown(),this.performUpdate()}performUpdate(){let e=this.#n();this.#i({disabled:this.#t,groups:this.#o,selectedItem:e,actionTitle:z.Tooltip.getTooltipForActions(e.label(),St.RecorderActions.REPLAY_RECORDING),onButtonClick:()=>this.#l(),onItemSelected:o=>this.#c(o)},void 0,this.contentElement)}#s(){let e=[{name:J(q.speedGroup),items:[{value:z.RecordingPlayer.PlayRecordingSpeed.NORMAL,buttonIconName:"play",buttonLabel:()=>J(q.ReplayNormalButtonLabel),label:()=>J(q.ReplayNormalItemLabel)},{value:z.RecordingPlayer.PlayRecordingSpeed.SLOW,buttonIconName:"play",buttonLabel:()=>J(q.ReplaySlowButtonLabel),label:()=>J(q.ReplaySlowItemLabel)},{value:z.RecordingPlayer.PlayRecordingSpeed.VERY_SLOW,buttonIconName:"play",buttonLabel:()=>J(q.ReplayVerySlowButtonLabel),label:()=>J(q.ReplayVerySlowItemLabel)},{value:z.RecordingPlayer.PlayRecordingSpeed.EXTREMELY_SLOW,buttonIconName:"play",buttonLabel:()=>J(q.ReplayExtremelySlowButtonLabel),label:()=>J(q.ReplayExtremelySlowItemLabel)}]}];return this.#r.length&&e.push({name:J(q.extensionGroup),items:this.#r.map(o=>({value:Ke+o.getOrigin(),buttonIconName:"play",buttonLabel:()=>o.getName(),label:()=>o.getName()}))}),e}#n(){let e=this.#e?.replayExtension||this.#e?.speed||"";for(let o of this.#o)for(let r of o.items)if(r.value===e)return r;return this.#o[0].items[0]}#l(){let e=this.#e?.replayExtension||this.#e?.speed||"";if(e.startsWith(Ke)){let o=e.substring(Ke.length),r=this.#r.find(i=>i.getOrigin()===o);if(r){this.#e&&(this.#e.replayExtension=Ke+r.getOrigin()),this.onStartReplay&&this.onStartReplay(z.RecordingPlayer.PlayRecordingSpeed.NORMAL,r),this.performUpdate();return}}this.onStartReplay&&this.onStartReplay(this.#e?this.#e.speed:z.RecordingPlayer.PlayRecordingSpeed.NORMAL),this.performUpdate()}#c(e){this.#e&&(lr(e)?(this.#e.speed=e,this.#e.replayExtension=""):this.#e.replayExtension=e,this.performUpdate())}};var Lo={};Y(Lo,{AddStepPosition:()=>Dt,DEFAULT_VIEW:()=>$o,State:()=>Lt,StepView:()=>xe});import"../../ui/kit/kit.js";import*as $t from"../../core/i18n/i18n.js";import*as It from"../../core/platform/platform.js";import*as et from"../../ui/components/menus/menus.js";import*as Ve from"../../ui/legacy/legacy.js";import*as ze from"../../ui/lit/lit.js";import*as ne from"../../ui/visual_logging/visual_logging.js";import*as N from"./models/models.js";var To={};Y(To,{EditorState:()=>ge,StepEditor:()=>Ee});import*as kt from"../../core/i18n/i18n.js";import*as Tt from"../../core/platform/platform.js";import*as we from"../../ui/components/buttons/buttons.js";import*as Qe from"../../ui/components/suggestion_input/suggestion_input.js";import*as Mt from"../../ui/legacy/legacy.js";import*as gr from"../../ui/lit/lit.js";import*as M from"../../ui/visual_logging/visual_logging.js";import*as T from"./models/models.js";var Eo={};Y(Eo,{DEFAULT_VIEW:()=>wo,SelectorPicker:()=>Oe});import*as Rt from"../../core/common/common.js";import*as Et from"../../core/i18n/i18n.js";import*as Xe from"../../core/platform/platform.js";import*as H from"../../core/sdk/sdk.js";import*as wt from"../../ui/components/buttons/buttons.js";import*as So from"../../ui/legacy/legacy.js";import*as xt from"../../ui/lit/lit.js";import*as bo from"../../ui/visual_logging/visual_logging.js";import*as be from"./models/models.js";var yo=`:host{display:inline-block}.selector-picker{width:18px;height:18px}
/*# sourceURL=${import.meta.resolve("./selectorPicker.css")} */`;import*as ee from"./util/util.js";var{html:dr}=xt,bt="captureSelectors",Ro={selectorPicker:"Select an element in the page to update selectors"},cr=Et.i18n.registerUIStrings("panels/recorder/SelectorPicker.ts",Ro),pr=Et.i18n.getLocalizedString.bind(void 0,cr),wo=(t,e,o)=>{let{active:r,disabled:i,onClick:s}=t;xt.render(dr`
      <style>${yo}</style>
      <devtools-button
        @click=${s}
        .title=${pr(Ro.selectorPicker)}
        class="selector-picker"
        .size=${wt.Button.Size.SMALL}
        .iconName=${"select-element"}
        .active=${r}
        .disabled=${i}
        .variant=${wt.Button.Variant.ICON}
        jslog=${bo.toggle("selector-picker").track({click:!0})}
      ></devtools-button>
    `,o)},Oe=class t extends So.Widget.Widget{#t;#e=!1;#r=!1;#i;#o=new Rt.Mutex.Mutex;#s=new Map;#n=new Map;onSelectorPicked;onAttributeRequested;constructor(e,o){super(e,{useShadowDom:!0}),this.#t=o||wo}static get#l(){return H.TargetManager.TargetManager.instance()}set disabled(e){this.#e=e,this.requestUpdate()}performUpdate(){this.#t({active:this.#r,disabled:this.#e,onClick:this.#c.bind(this)},{},this.contentElement)}#c(e){e.preventDefault(),e.stopPropagation(),this.#u()}async#u(){return this.#r?await this.#a():await this.#v()}#v=()=>this.#o.run(async()=>{this.#r||(this.#r=!0,this.#i=await new Promise((e,o)=>{let r=setTimeout(o,1e3);this.onAttributeRequested?this.onAttributeRequested(i=>{clearTimeout(r),e(i)}):(clearTimeout(r),e(void 0))}),t.#l.observeTargets(this),this.requestUpdate())});#a=()=>this.#o.run(async()=>{this.#r&&(this.#r=!1,t.#l.unobserveTargets(this),t.#l.targets().map(this.targetRemoved.bind(this)),this.#i=void 0,this.requestUpdate())});targetAdded(e){if(e.type()!==H.Target.Type.FRAME)return;let o=this.#s.get(e);o||(o=new Rt.Mutex.Mutex,this.#s.set(e,o)),o.run(async()=>{await this.#w(e),await this.#S(e)})}targetRemoved(e){let o=this.#s.get(e);o&&o.run(async()=>{try{await this.#R(e),await this.#E(e)}catch{}})}#m=e=>{if(e.data.name!==bt)return;let o=e.data.executionContextId,r=H.TargetManager.TargetManager.instance().targets(),i=be.SDKUtils.findTargetByExecutionContext(r,o),s=be.SDKUtils.findFrameIdByExecutionContext(r,o);if(!i||!s)throw new Error(`No execution context found for the binding call + ${JSON.stringify(e.data)}`);let n=i.model(H.ResourceTreeModel.ResourceTreeModel);if(!n)throw new Error(`ResourceTreeModel instance is missing for the target: ${i.id()}`);let l=n.frameForId(s);if(!l)throw new Error("Frame is not found");this.onSelectorPicked&&this.onSelectorPicked({...JSON.parse(e.data.payload),...be.SDKUtils.getTargetFrameContext(i,l)}),this.#a()};async#S(e){let r=`${await ee.InjectedScript.get()};DevToolsRecorder.startSelectorPicker({getAccessibleName, getAccessibleRole}, ${JSON.stringify(this.#i?this.#i:void 0)}, ${ee.isDebugBuild})`,[{identifier:i}]=await Promise.all([e.pageAgent().invoke_addScriptToEvaluateOnNewDocument({source:r,worldName:ee.DEVTOOLS_RECORDER_WORLD_NAME,includeCommandLineAPI:!0}),be.SDKUtils.evaluateInAllFrames(ee.DEVTOOLS_RECORDER_WORLD_NAME,e,r)]);this.#n.set(e,i)}async#R(e){let o=this.#n.get(e);Xe.assertNotNullOrUndefined(o),this.#n.delete(e),await e.pageAgent().invoke_removeScriptToEvaluateOnNewDocument({identifier:o}),await be.SDKUtils.evaluateInAllFrames(ee.DEVTOOLS_RECORDER_WORLD_NAME,e,"DevToolsRecorder.stopSelectorPicker()")}async#w(e){let o=e.model(H.RuntimeModel.RuntimeModel);Xe.assertNotNullOrUndefined(o),o.addEventListener(H.RuntimeModel.Events.BindingCalled,this.#m),await o.addBinding({name:bt,executionContextName:ee.DEVTOOLS_RECORDER_WORLD_NAME})}async#E(e){await e.runtimeAgent().invoke_removeBinding({name:bt});let o=e.model(H.RuntimeModel.RuntimeModel);Xe.assertNotNullOrUndefined(o),o.removeEventListener(H.RuntimeModel.Events.BindingCalled,this.#m)}wasShown(){super.wasShown(),this.requestUpdate()}wasHidden(){super.wasHidden(),this.#a()}};var xo=`*{box-sizing:border-box;padding:0;margin:0;font-size:inherit}:host{display:block}.row{display:flex;flex-direction:row;color:var(--sys-color-token-property-special);font-family:var(--monospace-font-family);font-size:var(--monospace-font-size);align-items:center;line-height:18px;margin-top:3px}.row devtools-button{line-height:1;margin-left:0.5em}.separator{margin-right:0.5em;color:var(--sys-color-on-surface)}.padded{margin-left:2em}.padded.double{margin-left:4em}.inline-button{width:18px;height:18px;opacity:0%;visibility:hidden;transition:opacity 200ms;flex-shrink:0}.row:focus-within .inline-button,
.row:hover .inline-button{opacity:100%;visibility:visible}.wrapped.row{flex-wrap:wrap}.gap.row{gap:5px}.gap.row devtools-button{margin-left:0}.regular-font{font-family:inherit;font-size:inherit}.no-margin{margin:0}.row-buttons{margin-top:3px}.error{margin:3px 0 var(--sys-size-4);padding:var(--sys-size-5) var(--sys-size-6);background:var(--sys-color-error-container);color:var(--sys-color-error)}
/*# sourceURL=${import.meta.resolve("./stepEditor.css")} */`;import{ArrayAssignments as P,assert as Ct,deepFreeze as Ze,immutableDeepAssign as Re,InsertAssignment as Je,SharedObject as ur}from"./util/util.js";var{html:L,render:hr,Directives:vr}=gr,{live:re}=vr,{widget:mr}=Mt.Widget,fr=Object.freeze({string:t=>t.trim(),number:t=>{let e=parseFloat(t);return Number.isNaN(e)?0:e},boolean:t=>t.toLowerCase()==="true"}),Co=Object.freeze({selectors:"string",offsetX:"number",offsetY:"number",target:"string",frame:"number",assertedEvents:"string",value:"string",key:"string",operator:"string",count:"number",expression:"string",x:"number",y:"number",url:"string",type:"string",timeout:"number",duration:"number",button:"string",deviceType:"string",width:"number",height:"number",deviceScaleFactor:"number",isMobile:"boolean",hasTouch:"boolean",isLandscape:"boolean",download:"number",upload:"number",latency:"number",name:"string",parameters:"string",visible:"boolean",properties:"string",attributes:"string"}),A=Ze({selectors:[[".cls"]],offsetX:1,offsetY:1,target:"main",frame:[0],assertedEvents:[{type:"navigation",url:"https://example.com",title:"Title"}],value:"Value",key:"Enter",operator:">=",count:1,expression:"true",x:0,y:0,url:"https://example.com",timeout:5e3,duration:50,deviceType:"mouse",button:"primary",type:"click",width:800,height:600,deviceScaleFactor:1,isMobile:!1,hasTouch:!1,isLandscape:!0,download:1e3,upload:1e3,latency:25,name:"customParam",parameters:"{}",properties:"{}",attributes:[{name:"attribute",value:"value"}],visible:!0}),Pt=Ze({[T.Schema.StepType.Click]:{required:["selectors","offsetX","offsetY"],optional:["assertedEvents","button","deviceType","duration","frame","target","timeout"]},[T.Schema.StepType.DoubleClick]:{required:["offsetX","offsetY","selectors"],optional:["assertedEvents","button","deviceType","frame","target","timeout"]},[T.Schema.StepType.Hover]:{required:["selectors"],optional:["assertedEvents","frame","target","timeout"]},[T.Schema.StepType.Change]:{required:["selectors","value"],optional:["assertedEvents","frame","target","timeout"]},[T.Schema.StepType.KeyDown]:{required:["key"],optional:["assertedEvents","target","timeout"]},[T.Schema.StepType.KeyUp]:{required:["key"],optional:["assertedEvents","target","timeout"]},[T.Schema.StepType.Scroll]:{required:[],optional:["assertedEvents","frame","target","timeout","x","y"]},[T.Schema.StepType.Close]:{required:[],optional:["assertedEvents","target","timeout"]},[T.Schema.StepType.Navigate]:{required:["url"],optional:["assertedEvents","target","timeout"]},[T.Schema.StepType.WaitForElement]:{required:["selectors"],optional:["assertedEvents","attributes","count","frame","operator","properties","target","timeout","visible"]},[T.Schema.StepType.WaitForExpression]:{required:["expression"],optional:["assertedEvents","frame","target","timeout"]},[T.Schema.StepType.CustomStep]:{required:["name","parameters"],optional:["assertedEvents","target","timeout"]},[T.Schema.StepType.EmulateNetworkConditions]:{required:["download","latency","upload"],optional:["assertedEvents","target","timeout"]},[T.Schema.StepType.SetViewport]:{required:["deviceScaleFactor","hasTouch","height","isLandscape","isMobile","width"],optional:["assertedEvents","target","timeout"]}}),F={notSaved:"Not saved: {error}",addAttribute:"Add {attributeName}",deleteRow:"Delete row",addFrameIndex:"Add frame index within the frame tree",removeFrameIndex:"Remove frame index",addSelectorPart:"Add a selector part",removeSelectorPart:"Remove a selector part",addSelector:"Add a selector",removeSelector:"Remove a selector",unknownActionType:"Enter a valid action type"},yr=kt.i18n.registerUIStrings("panels/recorder/StepEditor.ts",F),W=kt.i18n.getLocalizedString.bind(void 0,yr),Sr=t=>JSON.parse(JSON.stringify(t)),ge=class{static#t=new ur.SharedObject(()=>T.RecordingPlayer.RecordingPlayer.connectPuppeteer(),({browser:e})=>T.RecordingPlayer.RecordingPlayer.disconnectPuppeteer(e));static async default(e){let o={type:e},r=Pt[o.type],i=Promise.resolve();for(let s of r.required)i=Promise.all([i,(async()=>Object.assign(o,{[s]:await this.defaultByAttribute(o,s)}))()]);return await i,Object.freeze(o)}static async defaultByAttribute(e,o){return await this.#t.run(r=>{switch(o){case"assertedEvents":return Re(A.assertedEvents,new P({0:{url:r.page.url()||A.assertedEvents[0].url}}));case"url":return r.page.url()||A.url;case"height":return r.page.evaluate(()=>visualViewport.height).then(i=>i||A.height);case"width":return r.page.evaluate(()=>visualViewport.width).then(i=>i||A.width);default:return A[o]}})}static fromStep(e){let o=structuredClone(e);for(let r of["parameters","properties"])r in e&&e[r]!==void 0&&(o[r]=JSON.stringify(e[r]));if("attributes"in e&&e.attributes){o.attributes=[];for(let[r,i]of Object.entries(e.attributes))o.attributes.push({name:r,value:i})}return"selectors"in e&&(o.selectors=e.selectors.map(r=>typeof r=="string"?[r]:[...r])),Ze(o)}static toStep(e){let o=structuredClone(e);for(let r of["parameters","properties"]){let i=e[r];i&&Object.assign(o,{[r]:JSON.parse(i)})}if(e.attributes)if(e.attributes.length!==0){let r={};for(let{name:i,value:s}of e.attributes)Object.assign(r,{[i]:s});Object.assign(o,{attributes:r})}else"attributes"in o&&delete o.attributes;if(e.selectors){let r=e.selectors.filter(i=>i.length>0).map(i=>i.length===1?i[0]:[...i]);r.length!==0?Object.assign(o,{selectors:r}):"selectors"in o&&delete o.selectors}return e.frame?.length===0&&"frame"in o&&delete o.frame,Sr(T.SchemaUtils.parseStep(o))}};function ie(t,e){if(!t.disabled)return L`
    <devtools-button
      title=${e.title}
      .accessibleLabel=${e.title}
      .size=${we.Button.Size.SMALL}
      .iconName=${e.iconName}
      .variant=${we.Button.Variant.ICON}
      jslog=${M.action(e.class).track({click:!0})}
      class="inline-button ${e.class}"
      @click=${e.onClick}
    ></devtools-button>
  `}function Ue(t,e){if(!(t.disabled||![...Pt[t.state.type].optional].includes(e)||t.disabled))return L`<devtools-button
    .size=${we.Button.Size.SMALL}
    .iconName=${"bin"}
    .variant=${we.Button.Variant.ICON}
    .title=${W(F.deleteRow)}
    class="inline-button delete-row"
    data-attribute=${e}
    jslog=${M.action("delete").track({click:!0})}
    @click=${t.handleDeleteRowClick(e)}
  ></devtools-button>`}var br=(t,e,o)=>{let r=new Set;function i(c){return r.add("type"),L`<div class="row attribute" data-attribute="type" jslog=${M.treeItem("type").track({resize:!0})}>
      <div id="type">type<span class="separator">:</span></div>
      <devtools-suggestion-input
        aria-labelledby="type"
        .disabled=${!c||t.disabled}
        .options=${Object.values(T.Schema.StepType)}
        .placeholder=${A.type}
        .value=${re(t.state.type)}
        @blur=${t.handleTypeInputBlur}
      ></devtools-suggestion-input>
    </div>`}function s(c){r.add(c);let d=t.state[c]?.toString();if(d!==void 0)return L`<div class="row attribute" data-attribute=${c} jslog=${M.treeItem(Tt.StringUtilities.toKebabCase(c)).track({resize:!0})}>
      <div id=${c}>${c}<span class="separator">:</span></div>
      <devtools-suggestion-input
        .disabled=${t.disabled}
        aria-labelledby=${c}
        .placeholder=${A[c].toString()}
        .value=${re(d)}
        .mimeType=${(()=>{switch(c){case"expression":return"text/javascript";case"properties":return"application/json";default:return""}})()}
        @blur=${t.handleInputBlur({attribute:c,from(p){if(!(t.state[c]===void 0||t.state[c]===p))return{[c]:p}}})}
      ></devtools-suggestion-input>
      ${Ue(t,c)}
    </div>`}function n(){if(r.add("frame"),t.state.frame!==void 0)return L`
      <div class="attribute" data-attribute="frame" jslog=${M.treeItem("frame").track({resize:!0})}>
        <div class="row">
          <div id="frame">frame<span class="separator">:</span></div>
          ${Ue(t,"frame")}
        </div>
        ${t.state.frame.map((c,d,p)=>L`
            <div class="padded row">
              <devtools-suggestion-input
                aria-labelledby="frame"
                .disabled=${t.disabled}
                .placeholder=${A.frame[0].toString()}
                .value=${re(c.toString())}
                data-path=${`frame.${d}`}
                @blur=${t.handleInputBlur({attribute:"frame",from(U){if(!(t.state.frame?.[d]===void 0||t.state.frame[d]===U))return{frame:new P({[d]:U})}}})}
              ></devtools-suggestion-input>
              ${ie(t,{class:"add-frame",title:W(F.addFrameIndex),iconName:"plus",onClick:t.handleAddOrRemoveClick({frame:new P({[d+1]:new Je(A.frame[0])})},`devtools-suggestion-input[data-path="frame.${d+1}"]`)})}
              ${ie(t,{class:"remove-frame",title:W(F.removeFrameIndex),iconName:"minus",onClick:t.handleAddOrRemoveClick({frame:new P({[d]:void 0})},`devtools-suggestion-input[data-path="frame.${Math.min(d,p.length-2)}"]`)})}
            </div>
          `)}
      </div>
    `}function l(){if(r.add("selectors"),t.state.selectors!==void 0)return L`<div class="attribute" data-attribute="selectors" jslog=${M.treeItem("selectors")}>
      <div class="row">
        <div>selectors<span class="separator">:</span></div>
        ${mr(Oe,{disabled:t.disabled,onSelectorPicked:t.handleSelectorPicked,onAttributeRequested:t.handleAttributeRequested})}
        ${Ue(t,"selectors")}
      </div>
      ${t.state.selectors.map((c,d,p)=>L`<div class="padded row" data-selector-path=${d}>
            <div id="selector-${d}">selector #${d+1}<span class="separator">:</span></div>
            ${ie(t,{class:"add-selector",title:W(F.addSelector),iconName:"plus",onClick:t.handleAddOrRemoveClick({selectors:new P({[d+1]:new Je(structuredClone(A.selectors[0]))})},`devtools-suggestion-input[data-path="selectors.${d+1}.0"]`)})}
            ${ie(t,{class:"remove-selector",title:W(F.removeSelector),iconName:"minus",onClick:t.handleAddOrRemoveClick({selectors:new P({[d]:void 0})},`devtools-suggestion-input[data-path="selectors.${Math.min(d,p.length-2)}.0"]`)})}
          </div>
          ${c.map((U,k,B)=>L`<div
              class="double padded row"
              data-selector-path="${d}.${k}"
            >
              <devtools-suggestion-input
                aria-labelledby="selector-${d}"
                .disabled=${t.disabled}
                .placeholder=${A.selectors[0][0]}
                .value=${re(U)}
                data-path=${`selectors.${d}.${k}`}
                @blur=${t.handleInputBlur({attribute:"selectors",from(he){if(!(t.state.selectors?.[d]?.[k]===void 0||t.state.selectors[d][k]===he))return{selectors:new P({[d]:new P({[k]:he})})}}})}
              ></devtools-suggestion-input>
              ${ie(t,{class:"add-selector-part",title:W(F.addSelectorPart),iconName:"plus",onClick:t.handleAddOrRemoveClick({selectors:new P({[d]:new P({[k+1]:new Je(A.selectors[0][0])})})},`devtools-suggestion-input[data-path="selectors.${d}.${k+1}"]`)})}
              ${ie(t,{class:"remove-selector-part",title:W(F.removeSelectorPart),iconName:"minus",onClick:t.handleAddOrRemoveClick({selectors:new P({[d]:new P({[k]:void 0})})},`devtools-suggestion-input[data-path="selectors.${d}.${Math.min(k,B.length-2)}"]`)})}
            </div>`)}`)}
    </div>`}function g(){if(r.add("assertedEvents"),t.state.assertedEvents!==void 0)return L`<div class="attribute" data-attribute="assertedEvents" jslog=${M.treeItem("asserted-events")}>
      <div class="row">
        <div>asserted events<span class="separator">:</span></div>
        ${Ue(t,"assertedEvents")}
      </div>
      ${t.state.assertedEvents.map((c,d)=>L` <div class="padded row" jslog=${M.treeItem("event-type")}>
            <div id="event-type">type<span class="separator">:</span></div>
            <div aria-labelledby="event-type">${c.type}</div>
          </div>
          <div class="padded row" jslog=${M.treeItem("event-title")}>
            <div id="event-title">title<span class="separator">:</span></div>
            <devtools-suggestion-input
              aria-labelledby="event-title"
              .disabled=${t.disabled}
              .placeholder=${A.assertedEvents[0].title}
              .value=${re(c.title??"")}
              @blur=${t.handleInputBlur({attribute:"assertedEvents",from(p){if(!(t.state.assertedEvents?.[d]?.title===void 0||t.state.assertedEvents[d].title===p))return{assertedEvents:new P({[d]:{title:p}})}}})}
            ></devtools-suggestion-input>
          </div>
          <div  id="event-url" class="padded row" jslog=${M.treeItem("event-url")}>
            <div>url<span class="separator">:</span></div>
            <devtools-suggestion-input
              aria-labelledby="event-url"
              .disabled=${t.disabled}
              .placeholder=${A.assertedEvents[0].url}
              .value=${re(c.url??"")}
              @blur=${t.handleInputBlur({attribute:"url",from(p){if(!(t.state.assertedEvents?.[d]?.url===void 0||t.state.assertedEvents[d].url===p))return{assertedEvents:new P({[d]:{url:p}})}}})}
            ></devtools-suggestion-input>
          </div>`)}
    </div> `}function v(){if(r.add("attributes"),t.state.attributes!==void 0)return L`<div class="attribute" data-attribute="attributes" jslog=${M.treeItem("attributes")}>
      <div class="row">
        <div>attributes<span class="separator">:</span></div>
        ${Ue(t,"attributes")}
      </div>
      ${t.state.attributes.map(({name:c,value:d},p,U)=>L`<div class="padded row" jslog=${M.treeItem("attribute")}>
          <devtools-suggestion-input
            .disabled=${t.disabled}
            .placeholder=${A.attributes[0].name}
            .value=${re(c)}
            data-path=${`attributes.${p}.name`}
            jslog=${M.key().track({change:!0})}
            @blur=${t.handleInputBlur({attribute:"attributes",from(k){if(!(t.state.attributes?.[p]?.name===void 0||t.state.attributes[p].name===k))return{attributes:new P({[p]:{name:k}})}}})}
          ></devtools-suggestion-input>
          <span class="separator">:</span>
          <devtools-suggestion-input
            .disabled=${t.disabled}
            .placeholder=${A.attributes[0].value}
            .value=${re(d)}
            data-path=${`attributes.${p}.value`}
            @blur=${t.handleInputBlur({attribute:"attributes",from(k){if(!(t.state.attributes?.[p]?.value===void 0||t.state.attributes[p].value===k))return{attributes:new P({[p]:{value:k}})}}})}
          ></devtools-suggestion-input>
          ${ie(t,{class:"add-attribute-assertion",title:W(F.addSelectorPart),iconName:"plus",onClick:t.handleAddOrRemoveClick({attributes:new P({[p+1]:new Je((()=>{{let k=new Set(U.map(({name:Ko})=>Ko)),B=A.attributes[0],he=B.name,qt=0;for(;k.has(he);)++qt,he=`${B.name}-${qt}`;return{...B,name:he}}})())})},`devtools-suggestion-input[data-path="attributes.${p+1}.name"]`)})}
          ${ie(t,{class:"remove-attribute-assertion",title:W(F.removeSelectorPart),iconName:"minus",onClick:t.handleAddOrRemoveClick({attributes:new P({[p]:void 0})},`devtools-suggestion-input[data-path="attributes.${Math.min(p,U.length-2)}.value"]`)})}
        </div>`)}
    </div>`}function a(){return[...Pt[t.state.type].optional].filter(d=>t.state[d]===void 0).map(d=>L`<devtools-button
          .variant=${we.Button.Variant.OUTLINED}
          class="add-row"
          data-attribute=${d}
          jslog=${M.action(`add-${Tt.StringUtilities.toKebabCase(d)}`)}
          @click=${t.handleAddRowClickEvent}
        >
          ${W(F.addAttribute,{attributeName:d})}
        </devtools-button>`)}let w=L`
    <style>${xo}</style>
    <div class="wrapper" jslog=${M.tree("step-editor")} >
      ${i(t.isTypeEditable)} ${s("target")}
      ${n()} ${l()}
      ${s("deviceType")} ${s("button")}
      ${s("url")} ${s("x")}
      ${s("y")} ${s("offsetX")}
      ${s("offsetY")} ${s("value")}
      ${s("key")} ${s("operator")}
      ${s("count")} ${s("expression")}
      ${s("duration")} ${g()}
      ${s("timeout")} ${s("width")}
      ${s("height")} ${s("deviceScaleFactor")}
      ${s("isMobile")} ${s("hasTouch")}
      ${s("isLandscape")} ${s("download")}
      ${s("upload")} ${s("latency")}
      ${s("name")} ${s("parameters")}
      ${s("visible")} ${s("properties")}
      ${v()}
      ${t.error?L`
            <div class="error">
              ${W(F.notSaved,{error:t.error})}
            </div>
          `:void 0}
      ${t.disabled?void 0:L`<div
            class="row-buttons wrapped gap row regular-font no-margin"
          >
            ${a()}
          </div>`}
    </div>
  `;for(let c of Object.keys(Co))if(!r.has(c))throw new Error(`The editable attribute ${c} does not have UI`);hr(w,o,{container:{listeners:{keydown:t.handleKeyDownEvent}}})},Ee=class extends Mt.Widget.Widget{#t;#e;#r=!0;#i=!1;#o;onStepEdited;onAttributeRequested;constructor(e,o=br){super(e,{useShadowDom:!0}),this.#t={type:T.Schema.StepType.WaitForElement},this.#o=o}set isTypeEditable(e){this.#r=e,this.requestUpdate()}set disabled(e){this.#i=e,this.requestUpdate()}set step(e){this.#t=Ze(ge.fromStep(e)),this.#e=void 0,this.requestUpdate()}performUpdate(){let e={state:this.#t,disabled:this.#i,error:this.#e,isTypeEditable:this.#r,handleInputBlur:this.#m,handleTypeInputBlur:this.#S,handleAddRowClickEvent:this.#R,handleDeleteRowClick:this.#u,handleSelectorPicked:this.#n,handleAttributeRequested:this.#l,handleAddOrRemoveClick:this.#c,handleKeyDownEvent:this.#a};this.#o(e,void 0,this.contentElement)}#s(e){try{this.onStepEdited?.(ge.toStep(e)),this.#t=e}catch(o){this.#e=o.message}this.requestUpdate()}#n=e=>{this.#s(Re(this.#t,{target:e.target,frame:e.frame,selectors:e.selectors.map(o=>typeof o=="string"?[o]:o),offsetX:e.offsetX,offsetY:e.offsetY}))};#l=e=>{this.onAttributeRequested?.(e)};#c=(e,o)=>r=>{r.preventDefault(),r.stopPropagation(),this.#s(Re(this.#t,e)),this.#v(o)};#u=e=>o=>{o.preventDefault(),o.stopPropagation(),this.#s(Re(this.#t,{[e]:void 0}))};#v=e=>{this.updateComplete.then(()=>{this.contentElement.querySelector(e)?.focus()})};#a=e=>{if(Ct(e instanceof KeyboardEvent),e.target instanceof Qe.SuggestionInput.SuggestionInput&&e.key==="Enter"){e.preventDefault(),e.stopPropagation();let o=this.contentElement.querySelectorAll("devtools-suggestion-input"),r=[...o].findIndex(i=>i===e.target);r>=0&&r+1<o.length?o[r+1].focus():e.target.blur()}};#m=e=>o=>{if(Ct(o.target instanceof Qe.SuggestionInput.SuggestionInput),o.target.disabled)return;let r=Co[e.attribute],i=fr[r](o.target.value),s=e.from.bind(this)(i);s&&this.#s(Re(this.#t,s))};#S=async e=>{if(Ct(e.target instanceof Qe.SuggestionInput.SuggestionInput),e.target.disabled)return;let o=e.target.value;if(o!==this.#t.type){if(!Object.values(T.Schema.StepType).includes(o)){this.#e=W(F.unknownActionType),this.requestUpdate();return}this.#s(await ge.default(o))}};#R=async e=>{e.preventDefault(),e.stopPropagation();let o=e.target.dataset.attribute;this.#s(Re(this.#t,{[o]:await ge.defaultByAttribute(this.#t,o)})),this.#v(`[data-attribute=${o}].attribute devtools-suggestion-input`)}};var ko=`*{margin:0;padding:0;box-sizing:border-box;font-size:inherit}.title-container{min-width:0;font-size:var(--sys-size-7);display:flex;flex-direction:row;gap:var(--sys-size-2);outline-offset:var(--sys-size-2);flex-grow:1;align-items:center}.action{display:flex;align-items:center}.title{flex:1;min-width:0}.is-start-of-group .title{font-weight:bold}.error-icon{display:none}.breakpoint-icon{visibility:hidden;cursor:pointer;opacity:0%;fill:var(--sys-color-primary);stroke:#1a73e8;transform:translate(-1.92px,-3px)}.circle-icon{fill:var(--sys-color-primary);stroke:var(--sys-color-cdt-base-container);stroke-width:var(--sys-size-3);r:5px;cx:var(--sys-size-5);cy:var(--sys-size-5)}.is-start-of-group:not(:first-of-type) .circle-icon{r:7px;fill:var(--sys-color-cdt-base-container);stroke:var(--sys-color-primary);stroke-width:var(--sys-size-2)}.step.is-success .circle-icon{fill:var(--sys-color-primary);stroke:var(--sys-color-primary)}.step.is-current .circle-icon{stroke-dasharray:24 10;animation:rotate 1s linear infinite;fill:var(--sys-color-cdt-base-container);stroke:var(--sys-color-primary);stroke-width:var(--sys-size-2)}.error{margin:var(--sys-size-8) 0 0;padding:var(--sys-size-5);background:var(--sys-color-error-container);color:var(--sys-color-error);position:relative}@keyframes rotate{0%{transform:translate(var(--sys-size-5),var(--sys-size-5)) rotate(0) translate(calc(-1 * var(--sys-size-5)),calc(-1 * var(--sys-size-5)))}100%{transform:translate(var(--sys-size-5),var(--sys-size-5)) rotate(360deg) translate(calc(-1 * var(--sys-size-5)),calc(-1 * var(--sys-size-5)))}}.step.is-error .circle-icon{fill:var(--sys-color-error);stroke:var(--sys-color-error)}.step.is-error .error-icon{display:block;transform:translate(var(--sys-size-3),var(--sys-size-3))}:host-context(.was-successful) .circle-icon{animation:flash-circle 2s}:host-context(.was-successful) .breakpoint-icon{animation:flash-breakpoint-icon 2s}@keyframes flash-circle{25%{fill:var(--override-color-recording-successful-text);stroke:var(--override-color-recording-successful-text)}75%{fill:var(--override-color-recording-successful-text);stroke:var(--override-color-recording-successful-text)}}@keyframes flash-breakpoint-icon{25%{fill:var(--override-color-recording-successful-text);stroke:var(--override-color-recording-successful-text)}75%{fill:var(--override-color-recording-successful-text);stroke:var(--override-color-recording-successful-text)}}.chevron{width:var(--sys-size-7);height:var(--sys-size-7);transition:200ms;position:absolute;top:var(--sys-size-7);left:var(--sys-size-11);transform:rotate(-90deg);color:var(--sys-color-on-surface)}.expanded .chevron{transform:rotate(0deg)}.is-start-of-group .chevron{top:34px}.details{display:none;margin-top:var(--sys-size-5);position:relative}.expanded .details{display:block}.step-details{overflow:auto}devtools-recorder-step-editor{border:var(--sys-size-1) solid var(--sys-color-neutral-outline);padding:3px 6px 6px;margin-left:calc(-1 * var(--sys-size-4));border-radius:3px}devtools-recorder-step-editor:hover{border:var(--sys-size-1) solid var(--sys-color-neutral-outline)}devtools-recorder-step-editor.is-selected{background-color:color-mix(in srgb,var(--sys-color-tonal-container),var(--sys-color-cdt-base-container) 50%);border:var(--sys-size-1) solid var(--sys-color-tonal-outline)}.summary{display:flex;flex-flow:row nowrap}.subtitle{font-weight:normal;color:var(--sys-color-on-surface-subtle);word-break:break-all;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.main-title{word-break:break-all;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.step-actions{border:none;border-radius:0;height:var(--sys-size-11);--override-select-menu-show-button-border-radius:0;--override-select-menu-show-button-outline:none;--override-select-menu-show-button-padding:0}.step.has-breakpoint .circle-icon{visibility:hidden}.step:not(.is-start-of-group).has-breakpoint .breakpoint-icon{visibility:visible;opacity:100%}.step:not(.is-start-of-group, .has-breakpoint) .icon:hover .circle-icon{transition:opacity 0.2s;opacity:0%}.step:not(.is-start-of-group, .has-breakpoint) .icon:hover .error-icon{visibility:hidden}.step:not(.is-start-of-group, .has-breakpoint) .icon:hover .breakpoint-icon{transition:opacity 0.2s;visibility:visible;opacity:50%}
/*# sourceURL=${import.meta.resolve("./stepView.css")} */`;var Io={};Y(Io,{DEFAULT_VIEW:()=>Ao,TimelineSection:()=>Ne});import*as Po from"../../ui/legacy/legacy.js";import*as Be from"../../ui/lit/lit.js";var Mo=`*{margin:0;padding:0;box-sizing:border-box;font-size:inherit}.timeline-section{position:relative;padding:var(--sys-size-5) 0 var(--sys-size-5) var(--sys-size-14);margin-left:var(--sys-size-5);--override-color-recording-successful-text:#36a854;--override-color-recording-successful-background:#e6f4ea}.overlay{position:absolute;width:100vw;height:100%;left:calc(-1 * var(--sys-size-13) - var(--sys-size-19));top:0;z-index:-1;pointer-events:none}@container (max-width: 400px){.overlay{left:calc(-1 * var(--sys-size-13))}}:hover .overlay{background:var(--sys-color-state-hover-on-subtle)}.is-selected .overlay{background:var(--sys-color-tonal-container)}:host-context(.is-stopped) .overlay{background:var(--sys-color-state-ripple-primary);outline:var(--sys-size-1) solid var(--sys-color-state-focus-ring);z-index:4}.is-start-of-group:not(:first-of-type){padding-top:var(--sys-size-8)}.is-end-of-group{padding-bottom:var(--sys-size-8)}.icon{position:absolute;left:var(--sys-size-3);transform:translateX(-50%);z-index:2}.bar{position:absolute;left:var(--sys-size-3);display:block;transform:translateX(-50%);top:18px;height:100%;z-index:1}.bar .background{fill:var(--sys-color-state-hover-on-subtle)}.bar .line{fill:var(--sys-color-primary)}.is-first-section .bar{height:100%;display:none}.is-first-section:not(.is-last-section) .bar{display:block}.is-last-section .bar .line{display:none}.is-last-section .bar .background{display:none}:host-context(.is-error) .bar .line{fill:var(--sys-color-error)}:host-context(.is-error) .bar .background{fill:var(--sys-color-error-container)}:host-context(.was-successful) .bar .background{animation:flash-background 2s}:host-context(.was-successful) .bar .line{animation:flash-line 2s}@keyframes flash-background{25%{fill:var(--override-color-recording-successful-background)}75%{fill:var(--override-color-recording-successful-background)}}@keyframes flash-line{25%{fill:var(--override-color-recording-successful-text)}75%{fill:var(--override-color-recording-successful-text)}}
/*# sourceURL=${import.meta.resolve("./timelineSection.css")} */`;var{html:Rr}=Be,Ao=(t,e,o)=>{let r={"timeline-section":!0,"is-end-of-group":t.isEndOfGroup,"is-start-of-group":t.isStartOfGroup,"is-first-section":t.isFirstSection,"is-last-section":t.isLastSection,"is-selected":t.isSelected};Be.render(Rr`
    <style>${Mo}</style>
    <div class=${Be.Directives.classMap(r)}>
      <div class="overlay"></div>
      <div class="icon"><slot name="icon"></slot></div>
      <svg width="24" height="100%" class="bar">
        <rect class="line" x="7" y="0" width="2" height="100%" />
      </svg>
      <slot></slot>
    </div>
  `,o)},Ne=class extends Po.Widget.Widget{#t=!1;#e=!1;#r=!1;#i=!1;#o=!1;#s;constructor(e,o=Ao){super(e,{useShadowDom:!0}),this.#s=o}set isEndOfGroup(e){this.#t=e,this.requestUpdate()}set isStartOfGroup(e){this.#e=e,this.requestUpdate()}set isFirstSection(e){this.#r=e,this.requestUpdate()}set isLastSection(e){this.#i=e,this.requestUpdate()}set isSelected(e){this.#o=e,this.requestUpdate()}performUpdate(){this.#s({isEndOfGroup:this.#t,isStartOfGroup:this.#e,isFirstSection:this.#r,isLastSection:this.#i,isSelected:this.#o},{},this.contentElement)}};var{html:ue}=ze,{widget:At}=Ve.Widget,m={setViewportClickTitle:"Set viewport",customStepTitle:"Custom step",clickStepTitle:"Click",doubleClickStepTitle:"Double click",hoverStepTitle:"Hover",emulateNetworkConditionsStepTitle:"Emulate network conditions",changeStepTitle:"Change",closeStepTitle:"Close",scrollStepTitle:"Scroll",keyUpStepTitle:"Key up",navigateStepTitle:"Navigate",keyDownStepTitle:"Key down",waitForElementStepTitle:"Wait for element",waitForExpressionStepTitle:"Wait for expression",elementRoleButton:"Button",elementRoleInput:"Input",elementRoleFallback:"Element",addStepBefore:"Add step before",addStepAfter:"Add step after",removeStep:"Remove step",openStepActions:"Open step actions",addBreakpoint:"Add breakpoint",removeBreakpoint:"Remove breakpoint",copyAs:"Copy as",stepManagement:"Manage steps",breakpoints:"Breakpoints"},wr=$t.i18n.registerUIStrings("panels/recorder/StepView.ts",m),f=$t.i18n.getLocalizedString.bind(void 0,wr),Lt=(n=>(n.DEFAULT="default",n.SUCCESS="success",n.CURRENT="current",n.OUTSTANDING="outstanding",n.ERROR="error",n.STOPPED="stopped",n))(Lt||{}),Dt=(o=>(o.BEFORE="before",o.AFTER="after",o))(Dt||{}),se="copy-step-as-";function Er(t){if(t.section)return t.section.title?t.section.title:ue`<span class="fallback">(No Title)</span>`;if(!t.step)throw new Error("Missing both step and section");switch(t.step.type){case N.Schema.StepType.CustomStep:return f(m.customStepTitle);case N.Schema.StepType.SetViewport:return f(m.setViewportClickTitle);case N.Schema.StepType.Click:return f(m.clickStepTitle);case N.Schema.StepType.DoubleClick:return f(m.doubleClickStepTitle);case N.Schema.StepType.Hover:return f(m.hoverStepTitle);case N.Schema.StepType.EmulateNetworkConditions:return f(m.emulateNetworkConditionsStepTitle);case N.Schema.StepType.Change:return f(m.changeStepTitle);case N.Schema.StepType.Close:return f(m.closeStepTitle);case N.Schema.StepType.Scroll:return f(m.scrollStepTitle);case N.Schema.StepType.KeyUp:return f(m.keyUpStepTitle);case N.Schema.StepType.KeyDown:return f(m.keyDownStepTitle);case N.Schema.StepType.WaitForElement:return f(m.waitForElementStepTitle);case N.Schema.StepType.WaitForExpression:return f(m.waitForExpressionStepTitle);case N.Schema.StepType.Navigate:return f(m.navigateStepTitle)}}function xr(t){switch(t){case"button":return f(m.elementRoleButton);case"input":return f(m.elementRoleInput);default:return f(m.elementRoleFallback)}}function Cr(t){if(!("selectors"in t))return"";let e=t.selectors.flat().find(r=>r.startsWith("aria/"));if(!e)return"";let o=e.match(/^aria\/(.+?)(\[role="(.+)"\])?$/);return o?`${xr(o[3])} "${o[1]}"`:""}function Tr(t){return t?t.url:""}function kr(t){return ue`
    <devtools-menu-button
      class="step-actions"
      title=${f(m.openStepActions)}
      aria-label=${f(m.openStepActions)}
      .populateMenuCall=${t.populateStepContextMenu}
      @keydown=${e=>{e.stopPropagation()}}
      jslog=${ne.dropDown("step-actions").track({click:!0})}
      .iconName=${"dots-vertical"}
    ></devtools-menu-button>
  `}var $o=(t,e,o)=>{if(!t.step&&!t.section)return;let r={step:!0,expanded:t.showDetails,"is-success":t.state==="success","is-current":t.state==="current","is-outstanding":t.state==="outstanding","is-error":t.state==="error","is-stopped":t.state==="stopped","is-start-of-group":t.isStartOfGroup,"is-first-section":t.isFirstSection,"has-breakpoint":t.hasBreakpoint},i=!!t.step,s=Er({step:t.step,section:t.section}),n=t.step?Cr(t.step):Tr(t.section);ze.render(ue`
    <style>${ko}</style>
    <div>
      <devtools-widget ${At(Ne,{isFirstSection:t.isFirstSection,isLastSection:t.isLastSection,isStartOfGroup:t.isStartOfGroup,isEndOfGroup:t.isEndOfGroup,isSelected:t.isSelected})}
        @contextmenu=${l=>{let g=new Ve.ContextMenu.ContextMenu(l);t.populateStepContextMenu(g),g.show()}}
        data-step-index=${t.stepIndex}
        data-section-index=${t.sectionIndex}
        @click=${l=>{l.stopPropagation();let g=t.step||t.section;g&&t.onStepClick(g)}}
        @mouseover=${()=>{let l=t.step||t.section;l&&t.onStepHover(l)}}
        class=${ze.Directives.classMap(r)}>
        <svg slot="icon" width="24" height="24" class="icon">
          <circle class="circle-icon"/>
          <g class="error-icon">
            <path d="M1.5 1.5L6.5 6.5" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
            <path d="M1.5 6.5L6.5 1.5" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
          </g>
          <path @click=${t.onBreakpointClick} jslog=${ne.action("breakpoint").track({click:!0})} class="breakpoint-icon" d="M2.5 5.5H17.7098L21.4241 12L17.7098 18.5H2.5V5.5Z"/>
        </svg>
        <div class="summary">
          <div class="title-container ${i?"action":""}"
            @click=${i?t.toggleShowDetails:void 0}
            @keydown=${i?t.onToggleShowDetailsKeydown:void 0}
            tabindex="0"
            jslog=${ne.sectionHeader().track({click:!0})}
            aria-role=${i?"button":""}
            aria-label=${i?"Show details for step":""}
          >
            ${i?ue`<devtools-icon
                    class="chevron"
                    jslog=${ne.expand().track({click:!0})}
                    name="triangle-down">
                  </devtools-icon>`:""}
            <div class="title">
              <div class="main-title" title=${s}>${s}</div>
              <div class="subtitle" title=${n}>${n}</div>
            </div>
          </div>
          ${kr(t)}
        </div>
        <div class="details">
          ${t.step&&ue`<devtools-widget ${At(Ee,{step:t.step,disabled:t.isPlaying,onStepEdited:t.stepEdited,onAttributeRequested:t.onAttributeRequested})}
            class=${t.isSelected?"is-selected":""}></devtools-widget>`}
          ${t.section?.causingStep&&ue`<devtools-widget ${At(Ee,{step:t.section.causingStep,isTypeEditable:!1,disabled:t.isPlaying,onStepEdited:t.stepEdited,onAttributeRequested:t.onAttributeRequested})}></devtools-widget>`}
          }
        </div>
        ${t.error&&ue`
          <div class="error" role="alert">
            ${t.error.message}
          </div>
        `}
      </devtools-widget>
    </div>
  `,o,{container:{classes:["step-view-widget"]}})},xe=class extends Ve.Widget.Widget{#t=new IntersectionObserver(e=>{this.#e.isVisible=e[0].isIntersecting});onStepChanged;onAddStep;onRemoveStep;onAddBreakpoint;onRemoveBreakpoint;onCopyStep;onAttributeRequested;#e={state:"default",showDetails:!1,isEndOfGroup:!1,isStartOfGroup:!1,stepIndex:0,sectionIndex:0,isFirstSection:!1,isLastSection:!1,isRecording:!1,isPlaying:!1,isVisible:!1,hasBreakpoint:!1,removable:!0,builtInConverters:[],extensionConverters:[],isSelected:!1,actions:[],stepEdited:this.#s.bind(this),onAttributeRequested:e=>this.onAttributeRequested?.(e),onBreakpointClick:this.#l.bind(this),handleStepAction:this.#n.bind(this),toggleShowDetails:this.#i.bind(this),onToggleShowDetailsKeydown:this.#o.bind(this),populateStepContextMenu:this.#u.bind(this),onStepClick:()=>{},onStepHover:()=>{}};#r;constructor(e,o){super(e,{useShadowDom:"pure"}),this.#r=o||$o}set step(e){this.#e.step=e,this.requestUpdate()}set section(e){this.#e.section=e,this.requestUpdate()}set state(e){let o=this.#e.state;this.#e.state=e,this.performUpdate(),this.#e.state!==o&&this.#e.state==="current"&&!this.#e.isVisible&&this.element.scrollIntoView()}set error(e){this.#e.error=e,this.requestUpdate()}set isEndOfGroup(e){this.#e.isEndOfGroup=e,this.requestUpdate()}set isStartOfGroup(e){this.#e.isStartOfGroup=e,this.requestUpdate()}set stepIndex(e){this.#e.stepIndex=e,this.requestUpdate()}set sectionIndex(e){this.#e.sectionIndex=e,this.requestUpdate()}set isFirstSection(e){this.#e.isFirstSection=e,this.requestUpdate()}set isLastSection(e){this.#e.isLastSection=e,this.requestUpdate()}set isRecording(e){this.#e.isRecording=e,this.requestUpdate()}set isPlaying(e){this.#e.isPlaying=e,this.requestUpdate()}set hasBreakpoint(e){this.#e.hasBreakpoint=e,this.requestUpdate()}set removable(e){this.#e.removable=e,this.requestUpdate()}set builtInConverters(e){this.#e.builtInConverters=e,this.requestUpdate()}set extensionConverters(e){this.#e.extensionConverters=e,this.requestUpdate()}set isSelected(e){this.#e.isSelected=e,this.requestUpdate()}set recorderSettings(e){this.#e.recorderSettings=e,this.requestUpdate()}set onStepClick(e){this.#e.onStepClick=e,this.requestUpdate()}set onStepHover(e){this.#e.onStepHover=e,this.requestUpdate()}get step(){return this.#e.step}get section(){return this.#e.section}wasShown(){super.wasShown(),this.#t.observe(this.element),this.requestUpdate()}willHide(){super.willHide(),this.#t.unobserve(this.element)}#i(){this.#e.showDetails=!this.#e.showDetails,this.requestUpdate()}#o(e){let o=e;(o.key==="Enter"||o.key===" ")&&(this.#i(),e.stopPropagation(),e.preventDefault())}#s(e){let o=this.#e.step||this.#e.section?.causingStep;if(!o)throw new Error("Expected step.");this.onStepChanged?.(o,e)}#n(e){switch(e.itemValue){case"add-step-before":{let o=this.#e.step||this.#e.section;if(!o)throw new Error("Expected step or section.");this.onAddStep?.(o,"before");break}case"add-step-after":{let o=this.#e.step||this.#e.section;if(!o)throw new Error("Expected step or section.");this.onAddStep?.(o,"after");break}case"remove-step":{let o=this.#e.section?.causingStep;if(!this.#e.step&&!o)throw new Error("Expected step.");this.onRemoveStep?.(this.#e.step||o);break}case"add-breakpoint":{if(!this.#e.step)throw new Error("Expected step");this.onAddBreakpoint?.(this.#e.stepIndex);break}case"remove-breakpoint":{if(!this.#e.step)throw new Error("Expected step");this.onRemoveBreakpoint?.(this.#e.stepIndex);break}default:{let o=e.itemValue;if(!o.startsWith(se))throw new Error("Unknown step action.");let r=this.#e.step||this.#e.section?.causingStep;if(!r)throw new Error("Step not found.");let i=o.substring(se.length);this.#e.recorderSettings&&(this.#e.recorderSettings.preferredCopyFormat=i),this.onCopyStep?.(structuredClone(r))}}}#l(){this.#e.hasBreakpoint?this.onRemoveBreakpoint?.(this.#e.stepIndex):this.onAddBreakpoint?.(this.#e.stepIndex),this.requestUpdate()}#c=()=>{let e=[];if(this.#e.isPlaying||(this.#e.step&&e.push({id:"add-step-before",label:f(m.addStepBefore),group:"stepManagement",groupTitle:f(m.stepManagement)}),e.push({id:"add-step-after",label:f(m.addStepAfter),group:"stepManagement",groupTitle:f(m.stepManagement)}),this.#e.removable&&e.push({id:"remove-step",group:"stepManagement",groupTitle:f(m.stepManagement),label:f(m.removeStep)})),this.#e.step&&!this.#e.isRecording&&(this.#e.hasBreakpoint?e.push({id:"remove-breakpoint",label:f(m.removeBreakpoint),group:"breakPointManagement",groupTitle:f(m.breakpoints)}):e.push({id:"add-breakpoint",label:f(m.addBreakpoint),group:"breakPointManagement",groupTitle:f(m.breakpoints)})),this.#e.step){for(let o of this.#e.builtInConverters||[])e.push({id:se+It.StringUtilities.toKebabCase(o.getId()),label:o.getFormatName(),group:"copy",groupTitle:f(m.copyAs)});for(let o of this.#e.extensionConverters||[])e.push({id:se+It.StringUtilities.toKebabCase(o.getId()),label:o.getFormatName(),group:"copy",groupTitle:f(m.copyAs),jslogContext:se+"extension"})}return e};#u(e){let o=this.#c(),r=o.filter(n=>n.id.startsWith(se)),i=o.filter(n=>!n.id.startsWith(se));for(let n of i)e.section(n.group).appendItem(n.label,()=>{this.#n(new et.Menu.MenuItemSelectedEvent(n.id))},{jslogContext:n.id});let s=r.find(n=>n.id===se+this.#e.recorderSettings?.preferredCopyFormat);if(s&&e.section("copy").appendItem(s.label,()=>{this.#n(new et.Menu.MenuItemSelectedEvent(s.id))},{jslogContext:s.id}),r.length){let n=e.section("copy").appendSubMenuItem(f(m.copyAs),!1,"copy");for(let l of r)l!==s&&n.section(l.group).appendItem(l.label,()=>{this.#n(new et.Menu.MenuItemSelectedEvent(l.id))},{jslogContext:l.id})}}performUpdate(){this.#e.actions=this.#c(),this.#r(this.#e,void 0,this.contentElement)}};var{html:h}=I,{widget:Me}=le.Widget,S={mobile:"Mobile",desktop:"Desktop",latency:"Latency: {value} ms",upload:"Upload: {value}",download:"Download: {value}",editReplaySettings:"Edit replay settings",replaySettings:"Replay settings",default:"Default",environment:"Environment",screenshotForSection:"Screenshot for this section",editTitle:"Edit title",requiredTitleError:"Title is required",recording:"Recording\u2026",endRecording:"End recording",recordingIsBeingStopped:"Stopping recording\u2026",timeout:"Timeout: {value} ms",network:"Network",timeoutLabel:"Timeout",timeoutExplanation:"The timeout setting (in milliseconds) applies to every action when replaying the recording. For example, if a DOM element identified by a CSS selector does not appear on the page within the specified timeout, the replay fails with an error.",cancelReplay:"Cancel replay",showCode:"Show code",hideCode:"Hide code",addAssertion:"Add assertion",performancePanel:"Performance panel",codeSidebarOpened:"Code sidebar opened",codeSidebarClosed:"Code sidebar closed"},Mr=Ce.i18n.registerUIStrings("panels/recorder/RecordingView.ts",S),R=Ce.i18n.getLocalizedString.bind(void 0,Mr),Nt=(o=>(o.PERFORMANCE_PANEL="timeline",o.DEFAULT="chrome-recorder",o))(Nt||{}),Ot=[Q.NetworkManager.NoThrottlingConditions,Q.NetworkManager.OfflineConditions,Q.NetworkManager.Slow3GConditions,Q.NetworkManager.Slow4GConditions,Q.NetworkManager.Fast4GConditions];function Pr({settings:t,replaySettingsExpanded:e,onSelectMenuLabelClick:o,onNetworkConditionsChange:r,onTimeoutInput:i,isRecording:s,replayState:n,onReplaySettingsKeydown:l,onToggleReplaySettings:g}){if(!t)return I.nothing;let v=[];t.viewportSettings&&(v.push(h`<div>${t.viewportSettings.isMobile?R(S.mobile):R(S.desktop)}</div>`),v.push(h`<div class="separator"></div>`),v.push(h`<div>${t.viewportSettings.width}×${t.viewportSettings.height} px</div>`));let a=[];if(!e)t.networkConditionsSettings?t.networkConditionsSettings.title?a.push(h`<div>${t.networkConditionsSettings.title}</div>`):a.push(h`<div>
          ${R(S.download,{value:Ce.ByteUtilities.bytesToString(t.networkConditionsSettings.download)})},
          ${R(S.upload,{value:Ce.ByteUtilities.bytesToString(t.networkConditionsSettings.upload)})},
          ${R(S.latency,{value:t.networkConditionsSettings.latency})}
        </div>`):a.push(h`<div>${Q.NetworkManager.NoThrottlingConditions.title instanceof Function?Q.NetworkManager.NoThrottlingConditions.title():Q.NetworkManager.NoThrottlingConditions.title}</div>`),a.push(h`<div class="separator"></div>`),a.push(h`<div>${R(S.timeout,{value:t.timeout||_.RecordingPlayer.defaultTimeout})}</div>`);else{let p=t.networkConditionsSettings?.i18nTitleKey||Q.NetworkManager.NoThrottlingConditions.i18nTitleKey,U=Ot.find(B=>B.i18nTitleKey===p),k="";U&&(k=U.title instanceof Function?U.title():U.title),a.push(h`<div class="editable-setting">
      <label class="wrapping-label" @click=${o}>
        ${R(S.network)}
        <select
            title=${k}
            jslog=${E.dropDown("network-conditions").track({change:!0})}
            @change=${r}>
      ${Ot.map(B=>h`
        <option jslog=${E.item(Ut.StringUtilities.toKebabCase(B.i18nTitleKey||""))}
                value=${B.i18nTitleKey||""} ?selected=${p===B.i18nTitleKey}>
                ${B.title instanceof Function?B.title():B.title}
        </option>`)}
    </select>
      </label>
    </div>`),a.push(h`<div class="editable-setting">
      <label class="wrapping-label" title=${R(S.timeoutExplanation)}>
        ${R(S.timeoutLabel)}
        <input
          @input=${i}
          required
          min=${_.SchemaUtils.minTimeout}
          max=${_.SchemaUtils.maxTimeout}
          value=${t.timeout||_.RecordingPlayer.defaultTimeout}
          jslog=${E.textField("timeout").track({change:!0})}
          class="devtools-text-input"
          type="number">
      </label>
    </div>`)}let w=!s&&!n.isPlaying,c={"settings-title":!0,expanded:e},d={expanded:e,settings:!0};return h`
    <div class="settings-row">
      <div class="settings-container">
        <div
          class=${I.Directives.classMap(c)}
          @keydown=${w&&l}
          @click=${w&&g}
          aria-expanded=${c.expanded??!1}
          tabindex="0"
          role="button"
          jslog=${E.action("replay-settings").track({click:!0})}
          aria-label=${R(S.editReplaySettings)}>
          <span>${R(S.replaySettings)}</span>
          ${w?h`<devtools-icon
                  class="chevron"
                  name="triangle-down">
                </devtools-icon>`:""}
        </div>
        <div class=${I.Directives.classMap(d)}>
          ${a.length?a:h`<div>${R(S.default)}</div>`}
        </div>
      </div>
      <div class="settings-container">
        <div class="settings-title">${R(S.environment)}</div>
        <div class="settings">
          ${v.length?v:h`<div>${R(S.default)}</div>`}
        </div>
      </div>
    </div>
  `}function Ar(t,e){return t.extensionDescriptor?h`
        <devtools-widget class="recorder-extension-view" ${Me($e,{descriptor:t.extensionDescriptor})}>
        </devtools-widget>
      `:h`
        <devtools-split-view
          direction="auto"
          sidebar-position="second"
          sidebar-initial-size="300"
          sidebar-visibility=${t.showCodeView?"":"hidden"}
        >
          <div slot="main">
            ${Dr(t)}
          </div>
          <div slot="sidebar" jslog=${E.pane("source-code").track({resize:!0})}>
            ${t.showCodeView?h`
            <div class="section-toolbar" jslog=${E.toolbar()}>
              <devtools-select-menu
                @selectmenuselected=${t.onCodeFormatChange}
                .showDivider=${!0}
                .showArrow=${!0}
                .sideButton=${!1}
                .showSelectedItem=${!0}
                .position=${Oo.Dialog.DialogVerticalPosition.BOTTOM}
                .buttonTitle=${t.converterName||""}
                .jslogContext=${"code-format"}
              >
                ${t.builtInConverters.map(o=>h`<devtools-menu-item
                    .value=${o.getId()}
                    .selected=${t.converterId===o.getId()}
                    jslog=${E.action().track({click:!0}).context(`converter-${Ut.StringUtilities.toKebabCase(o.getId())}`)}
                  >
                    ${o.getFormatName()}
                  </devtools-menu-item>`)}
                ${t.extensionConverters.map(o=>h`<devtools-menu-item
                    .value=${o.getId()}
                    .selected=${t.converterId===o.getId()}
                    jslog=${E.action().track({click:!0}).context("converter-extension")}
                  >
                    ${o.getFormatName()}
                  </devtools-menu-item>`)}
              </devtools-select-menu>
              <devtools-button
                title=${_.Tooltip.getTooltipForActions(R(S.hideCode),ke.RecorderActions.TOGGLE_CODE_VIEW)}
                .data=${{variant:ae.Button.Variant.ICON,size:ae.Button.Size.SMALL,iconName:"cross"}}
                @click=${t.showCodeToggle}
                jslog=${E.close().track({click:!0})}
              ></devtools-button>
            </div>
            ${Ir(t,e)}`:I.nothing}
          </div>
        </devtools-split-view>
      `}function Ir(t,e){if(!t.editorState)throw new Error("Unexpected: trying to render the text editor without editorState");return h`
    <div class="text-editor" jslog=${E.textField().track({change:!0})}>
      <devtools-text-editor .state=${t.editorState} ${I.Directives.ref(o=>{!o||!(o instanceof ot.TextEditor.TextEditor)||(e.highlightLinesInEditor=(r,i,s=!1)=>{let n=o.editor,l=o.createSelection({lineNumber:r+i,columnNumber:0},{lineNumber:r,columnNumber:0}),g=o.state.doc.lineAt(l.main.anchor);l=o.createSelection({lineNumber:r+i-1,columnNumber:g.length+1},{lineNumber:r,columnNumber:0}),n.dispatch({selection:l,effects:s?[Te.EditorView.scrollIntoView(l.main,{y:"nearest"})]:void 0})})})}></devtools-text-editor>
    </div>
  `}function $r(t){return t.screenshot?h`
      <img class="screenshot" src=${t.screenshot} alt=${R(S.screenshotForSection)} />
    `:null}function Lr(t){return t.replayState.isPlaying?h`
        <devtools-button .jslogContext=${"abort-replay"} @click=${t.onAbortReplay} .iconName=${"pause"} .variant=${ae.Button.Variant.OUTLINED}>
          ${R(S.cancelReplay)}
        </devtools-button>`:t.recorderSettings?h`${Me(Le,{settings:t.recorderSettings,replayExtensions:t.replayExtensions,onStartReplay:t.onTogglePlaying,disabled:t.replayState.isPlaying})}`:I.nothing}function Dr(t){return h`
      <div class="sections">
      ${t.showCodeView?"":h`<div class="section-toolbar">
        <devtools-button
          @click=${t.showCodeToggle}
          class="show-code"
          .data=${{variant:ae.Button.Variant.OUTLINED,title:_.Tooltip.getTooltipForActions(R(S.showCode),ke.RecorderActions.TOGGLE_CODE_VIEW)}}
          jslog=${E.toggleSubpane(ke.RecorderActions.TOGGLE_CODE_VIEW).track({click:!0})}
        >
          ${R(S.showCode)}
        </devtools-button>
      </div>`}
      ${t.sections.map((e,o)=>h`
            <div class="section">
              <div class="screenshot-wrapper">
                ${$r(e)}
              </div>
              <div class="content">
                <div class="steps">
                  ${Me(xe,{section:e,state:t.getSectionState(e),isStartOfGroup:!0,isEndOfGroup:e.steps.length===0,isFirstSection:o===0,isLastSection:o===t.sections.length-1&&e.steps.length===0,isSelected:t.selectedStep===(e.causingStep||null),sectionIndex:o,isRecording:t.isRecording,isPlaying:t.replayState.isPlaying,error:t.getSectionState(e)==="error"?t.currentError??void 0:void 0,hasBreakpoint:!1,removable:t.recording.steps.length>1&&!!e.causingStep,onStepClick:t.onStepClick,onStepHover:t.onStepHover,onStepChanged:t.onStepChanged,onAddStep:t.onAddStep,onRemoveStep:t.onRemoveStep,onAddBreakpoint:t.onAddBreakpoint,onRemoveBreakpoint:t.onRemoveBreakpoint,onAttributeRequested:t.onAttributeRequested,onCopyStep:t.onCopyStep})}
                  ${e.steps.map(r=>{let i=t.recording.steps.indexOf(r);return h`
                      <devtools-widget
                      ${Me(xe,{step:r,state:t.getStepState(r),error:t.currentStep===r?t.currentError??void 0:void 0,isFirstSection:!1,isLastSection:o===t.sections.length-1&&t.recording.steps[t.recording.steps.length-1]===r,isStartOfGroup:!1,isEndOfGroup:e.steps[e.steps.length-1]===r,stepIndex:i,hasBreakpoint:t.breakpointIndexes.has(i),sectionIndex:-1,isRecording:t.isRecording,isPlaying:t.replayState.isPlaying,removable:t.recording.steps.length>1,builtInConverters:t.builtInConverters,extensionConverters:t.extensionConverters,isSelected:t.selectedStep===r,recorderSettings:t.recorderSettings??void 0,onStepClick:t.onStepClick,onStepHover:t.onStepHover,onCopyStep:t.onCopyStep,onStepChanged:t.onStepChanged,onAddStep:t.onAddStep,onRemoveStep:t.onRemoveStep,onAddBreakpoint:t.onAddBreakpoint,onRemoveBreakpoint:t.onRemoveBreakpoint,onAttributeRequested:t.onAttributeRequested})}
                      jslog=${E.section("step").track({click:!0})}
                      ></devtools-widget>
                    `})}
                  ${!t.recordingTogglingInProgress&&t.isRecording&&o===t.sections.length-1?h`<devtools-button
                    class="step add-assertion-button"
                    .data=${{variant:ae.Button.Variant.OUTLINED,title:R(S.addAssertion),jslogContext:"add-assertion"}}
                    @click=${t.onAddAssertion}
                  >${R(S.addAssertion)}</devtools-button>`:void 0}
                  ${t.isRecording&&o===t.sections.length-1?h`<div class="step recording">${R(S.recording)}</div>`:null}
                </div>
              </div>
            </div>
      `)}
      </div>
    `}function Or(t){if(!t.recording)return I.nothing;let{title:e}=t.recording,o=!t.replayState.isPlaying&&!t.isRecording;return h`
    <div class="header">
      <div class="header-title-wrapper">
        <div class="header-title">
          <input @blur=${t.onTitleBlur}
                @keydown=${t.onTitleInputKeyDown}
                id="title-input"
                jslog=${E.value("title").track({change:!0})}
                class=${I.Directives.classMap({"has-error":t.isTitleInvalid,disabled:!o})}
                .value=${I.Directives.live(e)}
                .disabled=${!o}
                maxlength="300"
                >
          <div class="title-button-bar">
            <devtools-button
              @click=${t.onEditTitleButtonClick}
              .data=${{disabled:!o,variant:ae.Button.Variant.TOOLBAR,iconName:"edit",title:R(S.editTitle),jslogContext:"edit-title"}}
            ></devtools-button>
          </div>
        </div>
        ${t.isTitleInvalid?h`<div class="title-input-error-text">
          ${R(S.requiredTitleError)}
        </div>`:I.nothing}
      </div>
      ${!t.isRecording&&t.replayAllowed?h`<div class="actions">
              <devtools-button
                @click=${t.onMeasurePerformanceClick}
                .data=${{disabled:t.replayState.isPlaying,variant:ae.Button.Variant.OUTLINED,iconName:"performance",title:R(S.performancePanel),jslogContext:"measure-performance"}}
              >
                ${R(S.performancePanel)}
              </devtools-button>
              <div class="separator"></div>
              ${Lr(t)}
            </div>`:I.nothing}
    </div>`}var No=(t,e,o)=>{let r={wrapper:!0,"is-recording":t.isRecording,"is-playing":t.replayState.isPlaying,"was-successful":t.lastReplayResult===_.RecordingPlayer.ReplayResult.SUCCESS,"was-failure":t.lastReplayResult===_.RecordingPlayer.ReplayResult.FAILURE},i=t.recordingTogglingInProgress?R(S.recordingIsBeingStopped):R(S.endRecording);I.render(h`
    <style>${le.inspectorCommonStyles}</style>
    <style>${po}</style>
    <style>${Uo.textInputStyles}</style>
    <div @click=${t.onWrapperClick} class=${I.Directives.classMap(r)}>
      <div class="recording-view main">
        ${Or(t)}
        ${t.extensionDescriptor?h`
            <devtools-widget class="recorder-extension-view" ${Me($e,{descriptor:t.extensionDescriptor,onClose:()=>{o.dispatchEvent(new Event("recorderextensionviewclosed",{bubbles:!0,composed:!0}))}})}>
            </devtools-widget>`:h`
          ${Pr(t)}
          ${Ar(t,e)}
        `}
        ${t.isRecording?h`<div class="footer">
          <div class="controls">
            <devtools-widget
              class="control-button"
              ${Me(ce,{label:i,shape:"square",disabled:t.recordingTogglingInProgress,onClick:t.onRecordingFinished})}
              jslog=${E.toggle("toggle-recording").track({click:!0})}
              title=${_.Tooltip.getTooltipForActions(i,ke.RecorderActions.START_RECORDING)}
            >
            </devtools-widget>
          </div>
        </div>`:I.nothing}
      </div>
    </div>
  `,o)},Pe=class extends le.Widget.Widget{replayState={isPlaying:!1,isPausedOnBreakpoint:!1};isRecording=!1;recordingTogglingInProgress=!1;recording={title:"",steps:[]};currentStep;currentError;sections=[];settings;lastReplayResult;replayAllowed=!1;breakpointIndexes=new Set;extensionConverters=[];replayExtensions;extensionDescriptor;onPlayRecording;onNetworkConditionsChanged;onTimeoutChanged;onTitleChanged;onAddAssertion;onRecordingFinished;onAbortReplay;onStepChanged;onAddStep;onRemoveStep;onAddBreakpoint;onRemoveBreakpoint;onAttributeRequested;#t;get recorderSettings(){return this.#t}set recorderSettings(e){this.#t=e,this.#l=this.recorderSettings?.preferredCopyFormat??this.#e[0]?.getId(),this.#y()}#e=[];get builtInConverters(){return this.#e}set builtInConverters(e){this.#e=e,this.#l=this.recorderSettings?.preferredCopyFormat??this.#e[0]?.getId(),this.#y()}#r=!1;#i=null;#o=!1;#s=!1;#n="";#l="";#c;#u;#v=this.#L.bind(this);#a;#m={};constructor(e,o){super(e,{useShadowDom:!0}),this.#a=o||No}performUpdate(){let e=[...this.builtInConverters||[],...this.extensionConverters||[]].find(o=>o.getId()===this.#l)??this.builtInConverters[0];this.#a({breakpointIndexes:this.breakpointIndexes,builtInConverters:this.builtInConverters,converterId:this.#l,converterName:e?.getFormatName(),currentError:this.currentError??null,currentStep:this.currentStep??null,editorState:this.#u??null,extensionConverters:this.extensionConverters,extensionDescriptor:this.extensionDescriptor,isRecording:this.isRecording,isTitleInvalid:this.#r,lastReplayResult:this.lastReplayResult??null,recorderSettings:this.#t??null,recording:this.recording,recordingTogglingInProgress:this.recordingTogglingInProgress,replayAllowed:this.replayAllowed,replayExtensions:this.replayExtensions??[],replaySettingsExpanded:this.#o,replayState:this.replayState,sections:this.sections,selectedStep:this.#i??null,settings:this.settings??null,showCodeView:this.#s,onAddAssertion:()=>{this.onAddAssertion?.()},onRecordingFinished:()=>{this.onRecordingFinished?.()},getSectionState:this.#R.bind(this),getStepState:this.#S.bind(this),onAbortReplay:()=>{this.onAbortReplay?.()},onMeasurePerformanceClick:this.#U.bind(this),onTogglePlaying:(o,r)=>{this.onPlayRecording?.({targetPanel:"chrome-recorder",speed:o,extension:r})},onStepChanged:(o,r)=>this.onStepChanged?.(o,r),onAddStep:(o,r)=>this.onAddStep?.(o,r),onRemoveStep:o=>this.onRemoveStep?.(o),onAddBreakpoint:o=>this.onAddBreakpoint?.(o),onRemoveBreakpoint:o=>this.onRemoveBreakpoint?.(o),onAttributeRequested:o=>this.onAttributeRequested?.(o),onCodeFormatChange:this.#D.bind(this),onCopyStep:this.#$.bind(this),onEditTitleButtonClick:this.#I.bind(this),onNetworkConditionsChange:this.#d.bind(this),onReplaySettingsKeydown:this.#M.bind(this),onSelectMenuLabelClick:this.#p.bind(this),onStepClick:this.#E.bind(this),onStepHover:this.#w.bind(this),onTimeoutInput:this.#C.bind(this),onTitleBlur:this.#P.bind(this),onTitleInputKeyDown:this.#A.bind(this),onToggleReplaySettings:this.#x.bind(this),onWrapperClick:this.#k.bind(this),showCodeToggle:this.showCodeToggle.bind(this)},this.#m,this.contentElement)}wasShown(){super.wasShown(),document.addEventListener("copy",this.#v),this.performUpdate()}willHide(){super.willHide(),document.removeEventListener("copy",this.#v)}scrollToBottom(){let e=this.contentElement?.querySelector(".sections");e&&(e.scrollTop=e.scrollHeight)}#S(e){if(!this.currentStep)return"default";if(e===this.currentStep)return this.currentError?"error":this.replayState?.isPlaying?this.replayState?.isPausedOnBreakpoint?"stopped":"current":"success";let o=this.recording.steps.indexOf(this.currentStep);return o===-1?"default":this.recording.steps.indexOf(e)<o?"success":"outstanding"}#R(e){let o=this.currentStep;if(!o)return"default";let r=this.sections.find(n=>n.steps.includes(o));if(!r&&this.currentError)return"error";if(e===r)return"success";let i=this.sections.indexOf(r),s=this.sections.indexOf(e);return i>=s?"success":"outstanding"}#w=e=>{let o="type"in e?e:e.causingStep;!o||this.#i||this.#T(o)};#E(e){let o="type"in e?e:e.causingStep||null;this.#i!==o&&(this.#i=o,this.performUpdate(),o&&this.#T(o,!0))}#k(){this.#i&&(this.#i=null,this.performUpdate())}#M(e){e.key==="Enter"&&(e.preventDefault(),this.#x(e))}#x(e){e.stopPropagation(),this.#o=!this.#o,this.performUpdate()}#d(e){let o=e.target;if(o instanceof HTMLSelectElement){let r=Ot.find(i=>i.i18nTitleKey===o.value);this.onNetworkConditionsChanged?.(r?.i18nTitleKey===Q.NetworkManager.NoThrottlingConditions.i18nTitleKey?void 0:r)}}#C(e){let o=e.target;if(!o.checkValidity()){o.reportValidity();return}this.onTimeoutChanged?.(Number(o.value))}#P=e=>{let r=e.target.value.trim();if(!r){this.#r=!0,this.performUpdate();return}this.onTitleChanged?.(r)};#A=e=>{switch(e.code){case"Escape":case"Enter":e.target.blur(),e.stopPropagation();break}};#I=()=>{let e=this.contentElement.querySelector("#title-input");if(!e)throw new Error("Missing #title-input");e.focus()};#p=e=>{let o=e.target;o.matches(".wrapping-label")&&o.querySelector("devtools-select-menu")?.click()};async#f(e){let o=[...this.builtInConverters,...this.extensionConverters].find(i=>i.getId()===this.recorderSettings?.preferredCopyFormat);if(o||(o=this.builtInConverters[0]),!o)throw new Error("No default converter found");let r="";e?r=await o.stringifyStep(e):this.recording&&([r]=await o.stringify(this.recording)),tt.InspectorFrontendHost.InspectorFrontendHostInstance.copyText(r)}#$(e){this.#f(e)}async#L(e){e.target===document.body&&(e.preventDefault(),await this.#f(this.#i),tt.userMetrics.keyboardShortcutFired(ke.RecorderActions.COPY_RECORDING_OR_STEP))}#U(e){e.stopPropagation(),this.onPlayRecording?.({targetPanel:"timeline",speed:_.RecordingPlayer.PlayRecordingSpeed.NORMAL})}showCodeToggle=()=>{this.#s=!this.#s,this.#s?le.ARIAUtils.LiveAnnouncer.alert(R(S.codeSidebarOpened)):le.ARIAUtils.LiveAnnouncer.alert(R(S.codeSidebarClosed)),this.#y()};#y=async()=>{if(!this.recording)return;let e=[...this.builtInConverters||[],...this.extensionConverters||[]].find(n=>n.getId()===this.#l)??this.builtInConverters[0];if(!e)return;let[o,r]=await e.stringify(this.recording);this.#n=o,this.#c=r,this.#c?.shift();let i=e.getMediaType(),s=i?await Do.CodeHighlighter.languageFromMIME(i):null;this.#u=Te.EditorState.create({doc:this.#n,extensions:[ot.Config.baseConfiguration(this.#n),Te.EditorState.readOnly.of(!0),Te.EditorView.lineWrapping,s||[]]}),this.performUpdate(),this.contentElement.dispatchEvent(new Event("code-generated"))};#T=(e,o=!1)=>{if(!this.#c)return;let r=this.recording.steps.indexOf(e);if(r===-1)return;let i=this.#c[r*2],s=this.#c[r*2+1];this.#m.highlightLinesInEditor?.(i,s,o)};#D=e=>{this.#l=e.itemValue,this.recorderSettings&&(this.recorderSettings.preferredCopyFormat=e.itemValue),this.#y()}};var{ref:Br,repeat:Bt}=Ur,Vt,y={createRecording:"Create recording",importRecording:"Import recording",recordingImported:"Recording imported",deleteRecording:"Delete recording",recordingDeleted:"Recording deleted",noRecordings:"No recordings",numberOfRecordings:"recording(s)",continueReplay:"Continue",stepOverReplay:"Execute one step",exportRecording:"Export recording",startStopRecording:"Start/stop recording",replayRecording:"Replay recording",copyShortcut:"Copy recording or selected step",toggleCode:"Toggle code view",export:"Export",recordingExported:"Recording exported",exportViaExtensions:"Export via extensions",getExtensions:"Get extensions\u2026",sendFeedback:"Send feedback",header:"Nothing recorded yet",recordingDescription:"Use recordings to create automated end-to-end tests or performance traces",learnMore:"Learn more",doYouTrustThisCode:"Do you trust this recording?",doNotImport:'Don\u2019t import recordings you don\u2019t understand or haven\u2019t reviewed yourself into DevTools. This could allow attackers to steal your identity or take control of your computer. Type "{PH1}" below to allow importing.',allowImporting:"allow importing",typeAllowImporting:'Type "{PH1}"'},Vr=Gt.i18n.registerUIStrings("panels/recorder/RecorderPanel.ts",y),b=Gt.i18n.getLocalizedString.bind(void 0,Vr),{widget:zt}=C.Widget,Go="get-extensions-link",zr="https://goo.gle/recorder-extension-list",Fr="https://developer.chrome.com/docs/devtools/recorder",_r="https://goo.gle/recorder-feedback",qo=(i=>(i.START_PAGE="StartPage",i.ALL_RECORDINGS_PAGE="AllRecordingsPage",i.CREATE_RECORDING_PAGE="CreateRecordingPage",i.RECORDING_PAGE="RecordingPage",i))(qo||{});function jr(t){if(t.steps.length>4096)throw new Error("Recording with steps over 4096 is not allowed");if(t.title.length>300)throw new Error("Recording with title over 300 characters is not allowed")}var Ho=(t,e,o)=>{function r(){switch(t.currentPage){case"StartPage":return s();case"AllRecordingsPage":return i();case"RecordingPage":return n();case"CreateRecordingPage":return l()}}function i(){return te`
      <devtools-widget
        ${zt(Ie,{recordings:t.recordings.map(a=>({storageName:a.storageName,name:a.flow.title})),replayAllowed:t.replayAllowed,onCreateRecording:t.onCreateNewRecording,onDeleteRecording:t.onDeleteRecording,onOpenRecording:t.onRecordingSelected,onPlayRecording:t.onPlayRecordingByName})}
      >
      </devtools-widget>
    `}function s(){return te`
      <div class="empty-state" jslog=${K.section().context("start-view")}>
        <div class="empty-state-header">${b(y.header)}</div>
        <div class="empty-state-description">
          <span>${b(y.recordingDescription)}</span>
          <devtools-link
            class="devtools-link"
            href=${Fr}
            jslogcontext="learn-more"
          >${b(y.learnMore)}</devtools-link>
        </div>
        <devtools-button .variant=${de.Button.Variant.TONAL} jslogContext=${D.RecorderActions.CREATE_RECORDING} @click=${t.onCreateNewRecording}>${b(y.createRecording)}</devtools-button>
      </div>
    `}function n(){return te`
      <devtools-widget
          class="recording-view"
          ${zt(Pe,{recording:t.currentRecording?.flow??{title:"",steps:[]},replayState:t.replayState,isRecording:t.isRecording,recordingTogglingInProgress:t.isToggling,currentStep:t.currentStep,currentError:t.recordingError,sections:t.sections??[],settings:t.settings,recorderSettings:t.recorderSettings,lastReplayResult:t.lastReplayResult,replayAllowed:t.replayAllowed,breakpointIndexes:t.breakpointIndexes,builtInConverters:t.builtInConverters,extensionConverters:t.extensionConverters,replayExtensions:t.replayExtensions,extensionDescriptor:t.extensionDescriptor,onRecordingFinished:t.onRecordingFinished,onAddAssertion:t.handleAddAssertionEvent,onAbortReplay:t.onAbortReplay,onPlayRecording:t.onPlayRecording,onNetworkConditionsChanged:t.onNetworkConditionsChanged,onTimeoutChanged:t.onTimeoutChanged,onTitleChanged:t.handleRecordingTitleChanged,onStepChanged:t.handleRecordingChanged,onAddStep:t.handleStepAdded,onRemoveStep:t.handleStepRemoved,onAddBreakpoint:t.onAddBreakpoint,onRemoveBreakpoint:t.onRemoveBreakpoint,onAttributeRequested:a=>{a(t.currentRecording?.flow.selectorAttribute)}})}
          @recorderextensionviewclosed=${t.onExtensionViewClosed}
          ${C.Widget.widgetRef(Pe,a=>{e.recordingView=a})}
        ></devtools-widget>
    `}function l(){return te`
      <devtools-widget
        class="recording-view"
        ${zt(ve,{recorderSettings:t.recorderSettings,onRecordingStarted:t.onRecordingStarted,onRecordingCancelled:t.onRecordingCancelled})}
        ${C.Widget.widgetRef(ve,a=>{e.createRecordingView=a})}
      ></devtools-widget>
    `}let g=t.currentRecording?t.currentRecording.storageName:t.currentPage,v=[t.recordings.length===0?{value:"StartPage",name:b(y.noRecordings),selected:g==="StartPage"}:{value:"AllRecordingsPage",name:`${t.recordings.length} ${b(y.numberOfRecordings)}`,selected:g==="AllRecordingsPage"},...t.recordings.map(a=>({value:a.storageName,name:a.flow.title,selected:g===a.storageName}))];Nr(te`
        <style>${C.inspectorCommonStyles}</style>
        <style>${Zt}</style>
        <div class="wrapper">
          <div class="header" jslog=${K.toolbar()}>
            <devtools-button
              @click=${t.onCreateNewRecording}
              .data=${{variant:de.Button.Variant.TOOLBAR,iconName:"plus",disabled:t.replayState.isPlaying||t.isRecording||t.isToggling,title:u.Tooltip.getTooltipForActions(b(y.createRecording),D.RecorderActions.CREATE_RECORDING),jslogContext:D.RecorderActions.CREATE_RECORDING}}
            ></devtools-button>
            <div class="separator"></div>
            <select
              .disabled=${t.recordings.length===0||t.replayState.isPlaying||t.isRecording||t.isToggling}
              @click=${a=>a.stopPropagation()}
              @change=${t.onRecordingSelected}
              jslog=${K.dropDown("recordings").track({change:!0})}
            >
              ${Bt(v,a=>a.value,a=>te`<option .selected=${a.selected} value=${a.value}>${a.name}</option>`)}
            </select>
            <div class="separator"></div>
            <devtools-button
              @click=${t.onImportRecording}
              .data=${{variant:de.Button.Variant.TOOLBAR,iconName:"import",title:b(y.importRecording),jslogContext:"import-recording"}}
            ></devtools-button>
            <devtools-button
              id='origin'
              @click=${t.onExportRecording}
              ${Br(a=>{a instanceof HTMLElement&&(e.exportMenuButton=a)})}
              .data=${{variant:de.Button.Variant.TOOLBAR,iconName:"download",title:b(y.exportRecording),disabled:!t.currentRecording}}
              jslog=${K.dropDown("export-recording").track({click:!0})}
            ></devtools-button>
            <devtools-menu
              @menucloserequest=${t.onExportMenuClosed}
              @menuitemselected=${t.onExportOptionSelected}
              .origin=${t.getExportMenuButton}
              .showDivider=${!1}
              .showSelectedItem=${!1}
              .open=${t.exportMenuExpanded}
            >
              <devtools-menu-group .name=${b(y.export)}>
                ${Bt(t.builtInConverters,a=>te`
                    <devtools-menu-item
                      .value=${a.getId()}
                      jslog=${K.item(`converter-${Vo.StringUtilities.toKebabCase(a.getId())}`).track({click:!0})}>
                      ${a.getFormatName()}
                    </devtools-menu-item>
                  `)}
              </devtools-menu-group>
              <devtools-menu-group .name=${b(y.exportViaExtensions)}>
                ${Bt(t.extensionConverters,a=>te`
                    <devtools-menu-item
                     .value=${a.getId()}
                      jslog=${K.item("converter-extension").track({click:!0})}>
                    ${a.getFormatName()}
                    </devtools-menu-item>
                  `)}
                <devtools-menu-item .value=${Go}>
                  ${b(y.getExtensions)}
                </devtools-menu-item>
              </devtools-menu-group>
            </devtools-menu>
            <devtools-button
              @click=${t.onDeleteRecording}
              .data=${{variant:de.Button.Variant.TOOLBAR,iconName:"bin",disabled:!t.currentRecording||t.replayState.isPlaying||t.isRecording||t.isToggling,title:b(y.deleteRecording),jslogContext:"delete-recording"}}
            ></devtools-button>
            <div class="separator"></div>
            <devtools-button
              @click=${t.onContinueReplay}
              .data=${{variant:de.Button.Variant.PRIMARY_TOOLBAR,iconName:"resume",disabled:!t.replayState.isPausedOnBreakpoint,title:b(y.continueReplay),jslogContext:"continue-replay"}}
            ></devtools-button>
            <devtools-button
              @click=${t.onStepOverReplay}
              .data=${{variant:de.Button.Variant.TOOLBAR,iconName:"step-over",disabled:!t.replayState.isPausedOnBreakpoint,title:b(y.stepOverReplay),jslogContext:"step-over"}}
            ></devtools-button>
            <div class="feedback">
              <devtools-link class="devtools-link" title=${b(y.sendFeedback)} href=${_r} jslogcontext="feedback">${b(y.sendFeedback)}</devtools-link>
            </div>
            <div class="separator"></div>
            <devtools-shortcut-dialog
              .data=${{shortcuts:t.shortcutsInfo}} jslog=${K.action("show-shortcuts").track({click:!0})}
            ></devtools-shortcut-dialog>
          </div>
          ${t.importError?te`<div class='error'>Import error: ${t.importError.message}</div>`:""}
          ${r()}
        </div>
    `,o,{container:{listeners:{setrecording:t.onSetRecording}}})},Fe=class t extends C.Widget.VBox{static panelName="chrome-recorder";static instance(e={}){let{forceNew:o}=e;return(!Vt||o)&&(Vt=new t),Vt}#t;get currentRecordingSession(){return this.#t}set currentRecordingSession(e){this.#t!==e&&(this.#t=e,this.requestUpdate())}#e;get currentRecording(){return this.#e}set currentRecording(e){this.#e!==e&&(this.#e=e,this.requestUpdate())}#r;get currentStep(){return this.#r}set currentStep(e){this.#r!==e&&(this.#r=e,this.requestUpdate())}#i;get recordingError(){return this.#i}set recordingError(e){this.#i!==e&&(this.#i=e,this.requestUpdate())}#o=u.RecordingStorage.RecordingStorage.instance();#s=u.ScreenshotStorage.ScreenshotStorage.instance();#n=!1;get isRecording(){return this.#n}set isRecording(e){this.#n!==e&&(this.#n=e,this.requestUpdate())}#l=!1;get isToggling(){return this.#l}set isToggling(e){this.#l!==e&&(this.#l=e,this.requestUpdate())}#c=!0;#u;get recordingPlayer(){return this.#u}set recordingPlayer(e){this.#u!==e&&(this.#u=e,this.requestUpdate())}#v;get lastReplayResult(){return this.#v}set lastReplayResult(e){this.#v!==e&&(this.#v=e,this.requestUpdate())}#a={isPlaying:!1,isPausedOnBreakpoint:!1};#m="StartPage";get currentPage(){return this.#m}set currentPage(e){this.#m!==e&&(this.#m=e,this.requestUpdate())}#S;get previousPage(){return this.#S}set previousPage(e){this.#S!==e&&(this.#S=e,this.requestUpdate())}#R;#w;get sections(){return this.#w}set sections(e){this.#w!==e&&(this.#w=e,this.requestUpdate())}#E;get settings(){return this.#E}set settings(e){this.#E!==e&&(this.#E=e,this.requestUpdate())}#k;get importError(){return this.#k}set importError(e){this.#k!==e&&(this.#k=e,this.requestUpdate())}#M=!1;get exportMenuExpanded(){return this.#M}set exportMenuExpanded(e){this.#M!==e&&(this.#M=e,this.requestUpdate())}#x;#d=new Set;#C;#P=[];get extensionConverters(){return this.#P}set extensionConverters(e){this.#P!==e&&(this.#P=e,this.requestUpdate())}#A=[];get replayExtensions(){return this.#A}set replayExtensions(e){this.#A!==e&&(this.#A=e,this.requestUpdate())}#I;get viewDescriptor(){return this.#I}set viewDescriptor(e){this.#I!==e&&(this.#I=e,this.requestUpdate())}#p;#f=new u.RecorderSettings.RecorderSettings;#$=new u.RecorderShortcutHelper.RecorderShortcutHelper;#L=Z.Settings.Settings.instance().createSetting("disable-recorder-import-warning",!1,Z.Settings.SettingStorageType.SYNCED);#U=Z.Settings.Settings.instance().createSetting("disable-self-xss-warning",!1,Z.Settings.SettingStorageType.SYNCED);#y;#T;#D;constructor(e,o){let r=e||document.createElement("devtools-recorder-panel");super(r,{useShadowDom:"pure"}),this.#D=o||Ho,this.setHideOnDetach(),this.isRecording=!1,this.isToggling=!1,this.exportMenuExpanded=!1,this.currentPage="StartPage",this.#o.getRecordings().length&&this.#h("AllRecordingsPage");let i=Z.Settings.Settings.instance().moduleSetting("text-editor-indent").get();this.#C=Object.freeze([new G.JSONConverter.JSONConverter(i),new G.PuppeteerReplayConverter.PuppeteerReplayConverter(i),new G.PuppeteerConverter.PuppeteerConverter(i),new G.PuppeteerFirefoxConverter.PuppeteerFirefoxConverter(i),new G.LighthouseConverter.LighthouseConverter(i)]);let s=_t.ExtensionManager.ExtensionManager.instance();this.#V(s.extensions()),s.addEventListener(_t.ExtensionManager.Events.EXTENSIONS_UPDATED,n=>{this.#V(n.data)})}wasShown(){super.wasShown(),C.Context.Context.instance().setFlavor(t,this),this.requestUpdate(),this.updateComplete.then(()=>{this.focus()})}willHide(){super.willHide(),C.Context.Context.instance().setFlavor(t,null)}onDetach(){super.onDetach(),this.currentRecordingSession&&this.currentRecordingSession.stop(),this.#p&&(oe.RecorderPluginManager.RecorderPluginManager.instance().removeEventListener(oe.RecorderPluginManager.Events.SHOW_VIEW_REQUESTED,this.#p),this.#p=void 0)}#V(e){this.extensionConverters=e.filter(o=>o.getCapabilities().includes("export")).map((o,r)=>new G.ExtensionConverter.ExtensionConverter(r,o)),this.replayExtensions=e.filter(o=>o.getCapabilities().includes("replay"))}setIsRecordingStateForTesting(e){this.isRecording=e}setRecordingStateForTesting(e){this.#a.isPlaying=e.isPlaying,this.#a.isPausedOnBreakpoint=e.isPausedOnBreakpoint}setCurrentPageForTesting(e){this.#h(e)}getCurrentPageForTesting(){return this.currentPage}getCurrentRecordingForTesting(){return this.currentRecording}getStepBreakpointIndexesForTesting(){return[...this.#d.values()]}#b(){this.importError=void 0}async#H(e){let o=new Z.StringOutputStream.StringOutputStream,r=new zo.FileUtils.ChunkedFileReader(e,1e7);if(!await r.read(o))throw r.error()??new Error("Unknown");let s;try{s=u.SchemaUtils.parse(JSON.parse(o.data())),jr(s)}catch(n){this.importError=n;return}this.#g(await this.#o.upsertRecording(s)),this.#h("RecordingPage"),this.#b(),C.ARIAUtils.LiveAnnouncer.alert(b(y.recordingImported))}setCurrentRecordingForTesting(e){this.#g(e)}getSectionsForTesting(){return this.sections}#g(e,o={}){let{keepBreakpoints:r=!1,updateSession:i=!1}=o;this.recordingPlayer?.abort(),this.currentStep=void 0,this.recordingError=void 0,this.lastReplayResult=void 0,this.recordingPlayer=void 0,this.#a.isPlaying=!1,this.#a.isPausedOnBreakpoint=!1,this.#d=r?this.#d:new Set,e?(this.currentRecording=e,this.sections=u.Section.buildSections(e.flow.steps),this.settings=this.#W(e.flow),i&&this.currentRecordingSession&&this.currentRecordingSession.overwriteUserFlow(e.flow)):(this.currentRecording=void 0,this.sections=void 0,this.settings=void 0),this.#z()}#h(e){e!==this.currentPage&&(this.previousPage=this.currentPage,this.currentPage=e)}#W(e){let o=e.steps,r=o.findIndex(s=>s.type==="navigate"),i={timeout:e.timeout};for(let s=r-1;s>=0;s--){let n=o[s];if(!i.viewportSettings&&n.type==="setViewport"&&(i.viewportSettings=n),!i.networkConditionsSettings&&n.type==="emulateNetworkConditions"){i.networkConditionsSettings={...n};for(let l of[j.NetworkManager.OfflineConditions,j.NetworkManager.Slow3GConditions,j.NetworkManager.Slow4GConditions,j.NetworkManager.Fast4GConditions])j.NetworkManager.networkConditionsEqual({...l,title:l.i18nTitleKey||""},{...n,title:l.i18nTitleKey||"",key:`step_${s}_recorder_key`})&&(i.networkConditionsSettings.title=l.title instanceof Function?l.title():l.title,i.networkConditionsSettings.i18nTitleKey=l.i18nTitleKey)}}return i}#O(){let e=j.TargetManager.TargetManager.instance().primaryPageTarget();if(!e)throw new Error("Missing main page target");return e}#K(e){if(!this.sections)return null;for(let o of this.sections)if(o.steps.indexOf(e)!==-1)return o;return null}#z(){if(!this.sections||!this.currentRecording)return;let e=this.currentRecording.storageName;for(let o=0;o<this.sections.length;o++){let r=this.#s.getScreenshotForSection(e,o);this.sections[o].screenshot=r||void 0}this.requestUpdate()}#Y(){this.recordingPlayer?.abort()}async#X(e){if(!this.currentRecording||!this.#c)return;let o=oe.RecorderPluginManager.RecorderPluginManager.instance();this.#p&&(o.removeEventListener(oe.RecorderPluginManager.Events.SHOW_VIEW_REQUESTED,this.#p),this.#p=void 0);let r,i=new Promise(n=>{r=n});this.#p=n=>{let l=n.data;l.extensionOrigin===e.getOrigin()&&(this.#p&&(o.removeEventListener(oe.RecorderPluginManager.Events.SHOW_VIEW_REQUESTED,this.#p),this.#p=void 0),r(l))},o.addEventListener(oe.RecorderPluginManager.Events.SHOW_VIEW_REQUESTED,this.#p),e.replay(this.currentRecording.flow);let s=await i;this.viewDescriptor=s,x.userMetrics.recordingReplayStarted(x.UserMetrics.RecordingReplayStarted.REPLAY_VIA_EXTENSION)}async#N(e){if(!this.currentRecording||!this.#c)return;if(this.viewDescriptor&&(this.viewDescriptor=void 0),this.#p&&(oe.RecorderPluginManager.RecorderPluginManager.instance().removeEventListener(oe.RecorderPluginManager.Events.SHOW_VIEW_REQUESTED,this.#p),this.#p=void 0),e.extension)return await this.#X(e.extension);x.userMetrics.recordingReplayStarted(e.targetPanel!=="chrome-recorder"?x.UserMetrics.RecordingReplayStarted.REPLAY_WITH_PERFORMANCE_TRACING:x.UserMetrics.RecordingReplayStarted.REPLAY_ONLY),this.#a.isPlaying=!0,this.currentStep=void 0,this.recordingError=void 0,this.lastReplayResult=void 0;let o=this.currentRecording;this.#b(),await this.#F(),this.recordingPlayer=new u.RecordingPlayer.RecordingPlayer(this.currentRecording.flow,{speed:e.speed,breakpointIndexes:this.#d});let r=e.targetPanel==="timeline",i=new Set;this.recordingPlayer.addEventListener(u.RecordingPlayer.Events.STEP,async({data:{step:g,resolve:v}})=>{this.currentStep=g;let a=this.#K(g);if(this.sections&&a&&!i.has(a)){i.add(a);let w=this.sections.indexOf(a),c=await u.ScreenshotUtils.takeScreenshot();a.screenshot=c,u.ScreenshotStorage.ScreenshotStorage.instance().storeScreenshotForSection(o.storageName,w,c)}v()}),this.recordingPlayer.addEventListener(u.RecordingPlayer.Events.STOP,()=>{this.#a.isPausedOnBreakpoint=!0,this.requestUpdate()}),this.recordingPlayer.addEventListener(u.RecordingPlayer.Events.CONTINUE,()=>{this.#a.isPausedOnBreakpoint=!1,this.requestUpdate()}),this.recordingPlayer.addEventListener(u.RecordingPlayer.Events.ERROR,({data:g})=>{this.recordingError=g,r||(this.#a.isPlaying=!1,this.recordingPlayer=void 0),this.lastReplayResult=u.RecordingPlayer.ReplayResult.FAILURE;let v=g.message.toLowerCase();v.startsWith("could not find element")?x.userMetrics.recordingReplayFinished(x.UserMetrics.RecordingReplayFinished.TIMEOUT_ERROR_SELECTORS):v.startsWith("waiting for target failed")?x.userMetrics.recordingReplayFinished(x.UserMetrics.RecordingReplayFinished.TIMEOUT_ERROR_TARGET):x.userMetrics.recordingReplayFinished(x.UserMetrics.RecordingReplayFinished.OTHER_ERROR),this.element.dispatchEvent(new me)}),this.recordingPlayer.addEventListener(u.RecordingPlayer.Events.DONE,()=>{r||(this.#a.isPlaying=!1,this.recordingPlayer=void 0),this.lastReplayResult=u.RecordingPlayer.ReplayResult.SUCCESS,this.element.dispatchEvent(new me),x.userMetrics.recordingReplayFinished(x.UserMetrics.RecordingReplayFinished.SUCCESS)}),this.recordingPlayer.addEventListener(u.RecordingPlayer.Events.ABORT,()=>{this.currentStep=void 0,this.recordingError=void 0,this.lastReplayResult=void 0,this.#a.isPlaying=!1});let s=g=>{},n=new Promise(g=>{s=g}),l=null;if(e.targetPanel==="timeline"&&(l=new _o.PerformanceTracing.PerformanceTracing(this.#O(),{tracingBufferUsage(){},eventsRetrievalProgress(){},tracingComplete(g){s(g)}})),l&&await l.start(),this.#_(!1),await this.recordingPlayer.play(),this.#_(!0),l){await l.stop();let g=await n;if(this.#a.isPlaying=!1,this.recordingPlayer=void 0,await C.InspectorView.InspectorView.instance().showPanel(e.targetPanel),e.targetPanel==="timeline"){let v=new j.TraceObject.TraceObject(g);Z.Revealer.reveal(v)}}}async#F(){try{let e=Fo.DeviceModeModel.DeviceModeModel.instance();e.isDeviceModeOn()&&(e.toggleDeviceMode(),await this.#O().model(j.EmulationModel.EmulationModel)?.emulateDevice(null))}catch{}}#_(e){this.#O().model(j.EmulationModel.EmulationModel)?.setTouchEmulationAllowed(e)}async#J(e){let o=JSON.parse(e.detail);this.#g(await this.#o.upsertRecording(u.SchemaUtils.parse(o))),this.#h("RecordingPage"),this.#b(),this.element.dispatchEvent(new Ae)}getUserFlow(){return this.currentRecording?.flow}async#Q(e,o){if(!this.currentRecording)throw new Error("Current recording expected to be defined.");let r={...this.currentRecording,flow:{...this.currentRecording.flow,steps:this.currentRecording.flow.steps.map(i=>i===e?o:i)}};this.#g(await this.#o.upsertRecording(r.flow,r.storageName),{keepBreakpoints:!0,updateSession:!0})}async#Z(e,o){if(!this.currentRecording)throw new Error("Current recording expected to be defined.");let r,i=o;if("steps"in e){let v=this.sections?.indexOf(e);if(v===void 0||v===-1)throw new Error("There is no section to add a step to");if(o==="after")this.sections?.[v].steps.length?(r=this.sections?.[v].steps[0],i="before"):(r=this.sections?.[v].causingStep,i="after");else{if(v<=0)throw new Error("There is no section to add a step to");let a=this.sections?.[v-1];r=a?.steps[a.steps.length-1],i="after"}}else r=e;if(!r)throw new Error("Anchor step is not found when adding a step");let s=this.currentRecording.flow.steps,l=s.indexOf(r)+(i==="before"?0:1);s.splice(l,0,{type:u.Schema.StepType.WaitForElement,selectors:["body"]});let g={...this.currentRecording,flow:{...this.currentRecording.flow,steps:s}};this.#d=new Set([...this.#d.values()].map(v=>l>v?v:v+1)),this.#g(await this.#o.upsertRecording(g.flow,g.storageName),{keepBreakpoints:!0,updateSession:!0})}async#ee(e){if(!this.currentRecording)throw new Error("Current recording expected to be defined.");let o={...this.currentRecording.flow,title:e};this.#g(await this.#o.upsertRecording(o,this.currentRecording.storageName))}async#te(e){if(!this.currentRecording)throw new Error("Current recording expected to be defined.");let o=this.currentRecording.flow.steps,r=o.indexOf(e);o.splice(r,1);let i={...this.currentRecording.flow,steps:o};this.#d=new Set([...this.#d.values()].map(s=>r>s?s:r===s?-1:s-1).filter(s=>s>=0)),this.#g(await this.#o.upsertRecording(i,this.currentRecording.storageName),{keepBreakpoints:!0,updateSession:!0})}async#oe(e){if(!this.currentRecording)throw new Error("Current recording expected to be defined.");let o=this.currentRecording.flow.steps.findIndex(i=>i.type==="navigate");if(o===-1)throw new Error("Current recording does not have a navigate step");let r=this.currentRecording.flow.steps.findIndex((i,s)=>s>=o?!1:i.type==="emulateNetworkConditions");if(!e)r!==-1&&this.currentRecording.flow.steps.splice(r,1);else if(r===-1)this.currentRecording.flow.steps.splice(0,0,u.SchemaUtils.createEmulateNetworkConditionsStep({download:e.download,upload:e.upload,latency:e.latency}));else{let i=this.currentRecording.flow.steps[r];i.download=e.download,i.upload=e.upload,i.latency=e.latency}this.#g(await this.#o.upsertRecording(this.currentRecording.flow,this.currentRecording.storageName))}async#re(e){if(!this.currentRecording)throw new Error("Current recording expected to be defined.");this.currentRecording.flow.timeout=e,this.#g(await this.#o.upsertRecording(this.currentRecording.flow,this.currentRecording.storageName))}async#ie(e){let o;if(typeof e=="string")o=e;else{if(e.stopPropagation(),!this.currentRecording)return;o=this.currentRecording.storageName}await this.#o.deleteRecording(o),this.#s.deleteScreenshotsForRecording(o),this.requestUpdate(),C.ARIAUtils.LiveAnnouncer.alert(b(y.recordingDeleted)),(await this.#o.getRecordings()).length?this.#h("AllRecordingsPage"):this.#h("StartPage"),this.#g(void 0),this.#b()}#j(e){e?.stopPropagation(),this.#h("CreateRecordingPage"),this.#b()}async#G(e){await this.#F(),this.isToggling=!0,this.#b(),x.userMetrics.recordingToggled(x.UserMetrics.RecordingToggled.RECORDING_STARTED),this.currentRecordingSession=new u.RecordingSession.RecordingSession(this.#O(),{title:e.name,selectorAttribute:e.selectorAttribute,selectorTypesToRecord:e.selectorTypesToRecord.length?e.selectorTypesToRecord:Object.values(u.Schema.SelectorType)}),this.#g(await this.#o.upsertRecording(this.currentRecordingSession.cloneUserFlow()));let o=-1,r,i=async s=>{if(!this.sections)throw new Error("Could not find sections.");let n=this.sections.length-1,l=this.sections[n];if(r||o===n)return;r=u.ScreenshotUtils.takeScreenshot();let g=await r;r=void 0,l.screenshot=g,u.ScreenshotStorage.ScreenshotStorage.instance().storeScreenshotForSection(s.storageName,n,g),o=n,this.#z()};this.currentRecordingSession.addEventListener(u.RecordingSession.Events.RECORDING_UPDATED,async({data:s})=>{if(!this.currentRecording)throw new Error("No current recording found");this.#g(await this.#o.upsertRecording(s,this.currentRecording.storageName)),this.#y?.scrollToBottom(),await i(this.currentRecording)}),this.currentRecordingSession.addEventListener(u.RecordingSession.Events.RECORDING_STOPPED,async({data:s})=>{if(!this.currentRecording)throw new Error("No current recording found");x.userMetrics.keyboardShortcutFired(D.RecorderActions.START_RECORDING),this.#g(await this.#o.upsertRecording(s,this.currentRecording.storageName)),await this.#B()}),await this.currentRecordingSession.start(),this.isToggling=!1,this.isRecording=!0,this.#h("RecordingPage"),this.element.dispatchEvent(new fe(this.currentRecording.flow))}async#B(){if(!this.currentRecording||!this.currentRecordingSession)throw new Error("Recording was never started");this.isToggling=!0,this.#b(),x.userMetrics.recordingToggled(x.UserMetrics.RecordingToggled.RECORDING_FINISHED),await this.currentRecordingSession.stop(),this.currentRecordingSession=void 0,this.isToggling=!1,this.isRecording=!1,this.element.dispatchEvent(new fe(this.currentRecording.flow))}async onRecordingCancelled(){this.previousPage&&this.#h(this.previousPage)}async#q(e){let o;typeof e=="string"?o=e:o=e.target?.value,this.#g(await this.#o.getRecording(o)),this.currentRecording?this.#h("RecordingPage"):o==="StartPage"?this.#h("StartPage"):o==="AllRecordingsPage"&&this.#h("AllRecordingsPage")}async#se(e){if(typeof e.itemValue!="string")throw new Error("Invalid export option value");if(e.itemValue===Go){x.InspectorFrontendHost.InspectorFrontendHostInstance.openInNewTab(zr);return}if(!this.currentRecording)throw new Error("No recording selected");let o=e.itemValue,r=l=>l.getId()===o,i=this.#C.some(r),s=this.#C.find(r)||this.extensionConverters.find(r);if(!s)throw new Error("No recording selected");let[n]=await s.stringify(this.currentRecording.flow);if(await this.#ne(s.getFilename(this.currentRecording.flow),n),i)C.ARIAUtils.LiveAnnouncer.alert(b(y.recordingExported));else if(s.getId().startsWith(G.ExtensionConverter.EXTENSION_PREFIX))C.ARIAUtils.LiveAnnouncer.alert(b(y.recordingExported));else throw new Error("Could not find a metric for the export option with id = "+o)}async#ne(e,o){try{let i=await(await window.showSaveFilePicker({suggestedName:e})).createWritable();await i.write(o),await i.close()}catch(r){if(r.name==="AbortError")return;throw r}}async#ae(){if(!this.currentRecordingSession||!this.currentRecording)return;let e=this.currentRecordingSession.cloneUserFlow();e.steps.push({type:"waitForElement",selectors:[[".cls"]]}),this.#g(await this.#o.upsertRecording(e,this.currentRecording.storageName),{keepBreakpoints:!0,updateSession:!0}),await this.updateComplete,await this.#y?.updateComplete,this.#y?.contentElement?.querySelector(".section:last-child .step-view-widget:last-of-type")?.shadowRoot?.querySelector(".action")?.click()}async#le(){if(this.#L.get()||Ft.Runtime.Runtime.queryParam("isChromeForTesting")||Ft.Runtime.Runtime.queryParam("disableSelfXssWarnings")||this.#U.get())return!0;let e=await jo.TypeToAllowDialog.TypeToAllowDialog.show({jslogContext:{input:"confirm-import-recording-input",dialog:"confirm-import-recording-dialog"},message:b(y.doNotImport,{PH1:b(y.allowImporting)}),header:b(y.doYouTrustThisCode),typePhrase:b(y.allowImporting),inputPlaceholder:b(y.typeAllowImporting,{PH1:b(y.allowImporting)})});return e&&this.#L.set(!0),e}async#de(e){e.stopPropagation(),this.#b(),await this.#le()&&(this.#R=C.UIUtils.createFileSelectorElement(this.#H.bind(this)),this.#R.click())}async#ce(e){await this.#q(e),await this.#N({targetPanel:"chrome-recorder",speed:this.#f.speed})}#pe=e=>{this.#d=structuredClone(this.#d),this.#d.add(e),this.recordingPlayer?.updateBreakpointIndexes(this.#d),this.requestUpdate()};#ge=e=>{this.#d=structuredClone(this.#d),this.#d.delete(e),this.recordingPlayer?.updateBreakpointIndexes(this.#d),this.requestUpdate()};#ue(){this.viewDescriptor=void 0}handleActions(e){if(this.isActionPossible(e))switch(e){case D.RecorderActions.CREATE_RECORDING:this.#j();return;case D.RecorderActions.START_RECORDING:this.currentPage!=="CreateRecordingPage"&&!this.isRecording?this.#$.handleShortcut(this.#G.bind(this,{name:this.#f.defaultTitle,selectorTypesToRecord:this.#f.defaultSelectors,selectorAttribute:this.#f.selectorAttribute?this.#f.selectorAttribute:void 0})):this.currentPage==="CreateRecordingPage"?this.#T&&this.#$.handleShortcut(()=>{this.#T?.startRecording()}):this.isRecording&&this.#B();return;case D.RecorderActions.REPLAY_RECORDING:this.#N({targetPanel:"chrome-recorder",speed:this.#f.speed});return;case D.RecorderActions.TOGGLE_CODE_VIEW:{this.#y?.showCodeToggle();return}}}isActionPossible(e){switch(e){case D.RecorderActions.CREATE_RECORDING:return!this.isRecording&&!this.#a.isPlaying;case D.RecorderActions.START_RECORDING:return!this.#a.isPlaying;case D.RecorderActions.REPLAY_RECORDING:return this.currentPage==="RecordingPage"&&!this.#a.isPlaying;case D.RecorderActions.TOGGLE_CODE_VIEW:return this.currentPage==="RecordingPage";case D.RecorderActions.COPY_RECORDING_OR_STEP:return!1}}#he(){let e=o=>C.ShortcutRegistry.ShortcutRegistry.instance().shortcutsForAction(o).map(s=>s.title().split(/[\s+]+/).map(n=>({key:n.trim()})));return[{title:b(y.startStopRecording),rows:e(D.RecorderActions.START_RECORDING)},{title:b(y.replayRecording),rows:e(D.RecorderActions.REPLAY_RECORDING)},{title:b(y.copyShortcut),rows:x.Platform.isMac()?[[{key:"\u2318"},{key:"C"}]]:[[{key:"Ctrl"},{key:"C"}]]},{title:b(y.toggleCode),rows:e(D.RecorderActions.TOGGLE_CODE_VIEW)}]}#ve=()=>{if(!this.#x)throw new Error("#exportMenuButton not found");return this.#x};#me(e){e.stopPropagation(),this.#b(),this.exportMenuExpanded=!this.exportMenuExpanded}#fe(){this.exportMenuExpanded=!1}performUpdate(){let e=this.#o.getRecordings(),o=this,r={set exportMenuButton(i){o.#x=i},set recordingView(i){o.#y=i},set createRecordingView(i){o.#T=i}};this.#D({recordings:e,currentRecording:this.currentRecording,currentPage:this.currentPage,isRecording:this.isRecording,isToggling:this.isToggling,importError:this.importError,recordingError:this.recordingError,sections:this.sections??[],settings:this.settings,recorderSettings:this.#f,lastReplayResult:this.lastReplayResult,replayAllowed:this.#c,breakpointIndexes:this.#d,builtInConverters:this.#C,extensionConverters:this.extensionConverters,replayExtensions:this.replayExtensions,extensionDescriptor:this.viewDescriptor,exportMenuExpanded:this.exportMenuExpanded,replayState:this.#a,shortcutsInfo:this.#he(),currentStep:this.currentStep,onCreateNewRecording:this.#j.bind(this),onImportRecording:this.#de.bind(this),onExportRecording:this.#me.bind(this),onDeleteRecording:this.#ie.bind(this),onRecordingSelected:this.#q.bind(this),onPlayRecordingByName:this.#ce.bind(this),onPlayRecording:this.#N.bind(this),onAbortReplay:this.#Y.bind(this),onNetworkConditionsChanged:this.#oe.bind(this),onTimeoutChanged:this.#re.bind(this),handleRecordingTitleChanged:this.#ee.bind(this),handleRecordingChanged:this.#Q.bind(this),handleStepAdded:this.#Z.bind(this),handleStepRemoved:this.#te.bind(this),onAddBreakpoint:this.#pe.bind(this),onRemoveBreakpoint:this.#ge.bind(this),onExtensionViewClosed:this.#ue.bind(this),onExportMenuClosed:this.#fe.bind(this),onExportOptionSelected:this.#se.bind(this),onRecordingFinished:this.#B.bind(this),handleAddAssertionEvent:this.#ae.bind(this),onSetRecording:this.#J.bind(this),onContinueReplay:()=>this.recordingPlayer?.continue(),onStepOverReplay:()=>this.recordingPlayer?.stepOver(),getExportMenuButton:this.#ve.bind(this),onRecordingStarted:this.#G.bind(this),onRecordingCancelled:this.onRecordingCancelled.bind(this)},r,this.contentElement)}},jt=class{handleAction(e,o){return(async()=>{await C.ViewManager.ViewManager.instance().showView(Fe.panelName);let r=C.ViewManager.ViewManager.instance().view(Fe.panelName);r&&(await r.widget()).handleActions(o)})(),!0}};export{Yt as ControlButton,Qt as CreateRecordingView,ct as RecorderEvents,Wo as RecorderPanel,no as RecordingListView,Bo as RecordingView,fo as ReplaySection,Eo as SelectorPicker,To as StepEditor,Lo as StepView,Io as TimelineSection};
//# sourceMappingURL=recorder.js.map
