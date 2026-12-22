var L=Object.defineProperty;var $=(s,e)=>{for(var t in e)L(s,t,{get:e[t],enumerable:!0})};var H={};$(H,{HeadersView:()=>x,HeadersViewComponent:()=>u});import*as f from"../../../core/host/host.js";import*as p from"../../../core/i18n/i18n.js";import*as k from"../../../core/text_utils/text_utils.js";import*as C from"../../../models/persistence/persistence.js";import*as m from"../../../models/workspace/workspace.js";import*as a from"../../../ui/components/buttons/buttons.js";import*as E from"../../../ui/components/helpers/helpers.js";import*as y from"../../../ui/legacy/legacy.js";import*as c from"../../../ui/lit/lit.js";import*as o from"../../../ui/visual_logging/visual_logging.js";var w=`:host{flex-grow:1;padding:var(--sys-size-4)}.row{display:flex;flex-direction:row;color:var(--sys-color-token-property-special);font-family:var(--monospace-font-family);font-size:var(--monospace-font-size);align-items:center;line-height:var(--sys-typescale-body1-line-height)}.row devtools-button{line-height:1;margin-left:0.1em}.row devtools-button:nth-of-type(1){margin-left:0.8em}.padded{margin-left:2em}.separator{margin-right:0.5em;color:var(--sys-color-on-surface)}.editable{cursor:text;color:var(--sys-color-on-surface);overflow-wrap:break-word;min-height:18px;line-height:18px;min-width:0.5em;background:transparent;border:none;outline:none;display:inline-block}.editable.red{color:var(--sys-color-token-property-special)}.editable:hover,
.editable:focus{border:var(--sys-size-1) solid var(--sys-color-neutral-outline);border-radius:var(--sys-size-2)}.row .inline-button{opacity:0%;visibility:hidden;transition:opacity 200ms}.row:focus-within .inline-button:not([hidden]),
.row:hover .inline-button:not([hidden]){opacity:100%;visibility:visible}.center-wrapper{height:100%;display:flex;justify-content:center;align-items:center}.centered{margin:1em;max-width:300px;text-align:center}.error-header{font-weight:bold;margin-bottom:1em}.error-body{line-height:1.5em;color:var(--sys-color-token-subtle)}.add-block{margin-top:3px}.header-name,
.header-value{min-width:min-content}.link{color:var(--sys-color-primary);text-decoration:underline;cursor:pointer;outline-offset:var(--sys-size-2);padding:0}.learn-more-row{line-height:var(--sys-typescale-body1-line-height)}
/*# sourceURL=${import.meta.resolve("./HeadersView.css")} */`;var{html:l}=c,d={addHeader:"Add a header",removeHeader:"Remove this header",removeBlock:"Remove this '`ApplyTo`'-section",errorWhenParsing:"Error when parsing ''{PH1}''",parsingErrorExplainer:"This is most likely due to a syntax error in ''{PH1}''. Try opening this file in an external editor to fix the error or delete the file and re-create the override.",addOverrideRule:"Add override rule",learnMore:"Learn more"},S=p.i18n.registerUIStrings("panels/sources/components/HeadersView.ts",d),h=p.i18n.getLocalizedString.bind(void 0,S),g="header value",b=s=>`header-name-${s}`,x=class extends y.View.SimpleView{#t=new u;#e;constructor(e){super({title:p.i18n.lockedString("HeadersView"),viewId:"headers-view",jslog:`${o.pane("headers-view")}`}),this.#e=e,this.#e.addEventListener(m.UISourceCode.Events.WorkingCopyChanged,this.#r,this),this.#e.addEventListener(m.UISourceCode.Events.WorkingCopyCommitted,this.#n,this),this.element.appendChild(this.#t),this.#i()}async#i(){let e=await this.#e.requestContentData();this.#s(k.ContentData.ContentData.textOr(e,""))}#s(e){let t=!1,r=[];e=e||"[]";try{if(r=JSON.parse(e),!r.every(C.NetworkPersistenceManager.isHeaderOverride))throw new Error("Type mismatch after parsing")}catch{console.error("Failed to parse",this.#e.url(),"for locally overriding headers."),t=!0}this.#t.data={headerOverrides:r,uiSourceCode:this.#e,parsingError:t}}#r(){this.#s(this.#e.workingCopy())}#n(){this.#s(this.#e.workingCopy())}getComponent(){return this.#t}dispose(){this.#e.removeEventListener(m.UISourceCode.Events.WorkingCopyChanged,this.#r,this),this.#e.removeEventListener(m.UISourceCode.Events.WorkingCopyCommitted,this.#n,this)}},u=class extends HTMLElement{#t=this.attachShadow({mode:"open"});#e=[];#i=null;#s=!1;#r=null;#n="";constructor(){super(),this.#t.addEventListener("focusin",this.#p.bind(this)),this.#t.addEventListener("focusout",this.#v.bind(this)),this.#t.addEventListener("click",this.#b.bind(this)),this.#t.addEventListener("input",this.#y.bind(this)),this.#t.addEventListener("keydown",this.#c.bind(this)),this.#t.addEventListener("paste",this.#w.bind(this)),this.addEventListener("contextmenu",this.#g.bind(this))}set data(e){this.#e=e.headerOverrides,this.#i=e.uiSourceCode,this.#s=e.parsingError,E.ScheduledRender.scheduleRender(this,this.#E)}#c(e){let t=e.target;if(!t.matches(".editable"))return;let r=e;t.matches(".header-name")&&t.innerText===""&&(r.key==="Enter"||r.key==="Tab")?(e.preventDefault(),t.blur()):r.key==="Enter"?(e.preventDefault(),t.blur(),this.#m(t)):r.key==="Escape"&&(e.consume(),t.innerText=this.#n,t.blur(),this.#a(t))}#m(e){let t=Array.from(this.#t.querySelectorAll(".editable")),r=t.indexOf(e);r!==-1&&r+1<t.length&&t[r+1].focus()}#u(e){let t=window.getSelection(),r=document.createRange();r.selectNodeContents(e),t?.removeAllRanges(),t?.addRange(r)}#p(e){let t=e.target;t.matches(".editable")&&(this.#u(t),this.#n=t.innerText)}#v(e){let t=e.target;if(t.innerText===""){let i=t.closest(".row"),n=Number(i.dataset.blockIndex),v=Number(i.dataset.headerIndex);t.matches(".apply-to")?(t.innerText="*",this.#e[n].applyTo="*",this.#o()):t.matches(".header-name")&&this.#h(n,v)}window.getSelection()?.removeAllRanges(),this.#i?.commitWorkingCopy()}#g(e){if(!this.#i)return;let t=new y.ContextMenu.ContextMenu(e);t.appendApplicableItems(this.#i),t.show()}#l(e){let t=new Set(e.map(i=>i.name)),r=1;for(;t.has(b(r));)r++;return b(r)}#b(e){let t=e.target,r=t.closest(".row"),i=Number(r?.dataset.blockIndex||0),n=Number(r?.dataset.headerIndex||0);t.matches(".add-header")?(this.#e[i].headers.splice(n+1,0,{name:this.#l(this.#e[i].headers),value:g}),this.#r={blockIndex:i,headerIndex:n+1},this.#o()):t.matches(".remove-header")?this.#h(i,n):t.matches(".add-block")?(this.#e.push({applyTo:"*",headers:[{name:b(1),value:g}]}),this.#r={blockIndex:this.#e.length-1},this.#o()):t.matches(".remove-block")&&(this.#e.splice(i,1),this.#o())}#f(e,t){return!(t===0&&this.#e[e].headers.length===1&&this.#e[e].headers[t].name===b(1)&&this.#e[e].headers[t].value===g)}#h(e,t){this.#e[e].headers.splice(t,1),this.#e[e].headers.length===0&&this.#e[e].headers.push({name:this.#l(this.#e[e].headers),value:g}),this.#o()}#y(e){this.#a(e.target)}#a(e){let t=e.closest(".row"),r=Number(t.dataset.blockIndex),i=Number(t.dataset.headerIndex);e.matches(".header-name")&&(this.#e[r].headers[i].name=e.innerText,this.#o()),e.matches(".header-value")&&(this.#e[r].headers[i].value=e.innerText,this.#o()),e.matches(".apply-to")&&(this.#e[r].applyTo=e.innerText,this.#o())}#o(){this.#i?.setWorkingCopy(JSON.stringify(this.#e,null,2)),f.userMetrics.actionTaken(f.UserMetrics.Action.HeaderOverrideHeadersFileEdited)}#w(e){let t=e;if(e.preventDefault(),t.clipboardData){let r=t.clipboardData.getData("text/plain"),i=this.#t.getSelection()?.getRangeAt(0);if(!i)return;i.deleteContents();let n=document.createTextNode(r);i.insertNode(n),i.selectNodeContents(n),i.collapse(!1);let v=window.getSelection();v?.removeAllRanges(),v?.addRange(i),this.#a(e.target)}}#E(){if(!E.ScheduledRender.isScheduledRender(this))throw new Error("HeadersView render was not scheduled");if(this.#s){let e=this.#i?.name()||".headers";c.render(l`
        <style>${w}</style>
        <div class="center-wrapper">
          <div class="centered">
            <div class="error-header">${h(d.errorWhenParsing,{PH1:e})}</div>
            <div class="error-body">${h(d.parsingErrorExplainer,{PH1:e})}</div>
          </div>
        </div>
      `,this.#t,{host:this});return}if(c.render(l`
      <style>${w}</style>
      ${this.#e.map((e,t)=>l`
          ${this.#x(e.applyTo,t)}
          ${e.headers.map((r,i)=>l`
              ${this.#k(r,t,i)}
            `)}
        `)}
      <devtools-button
          .variant=${a.Button.Variant.OUTLINED}
          .jslogContext=${"headers-view.add-override-rule"}
          class="add-block">
        ${h(d.addOverrideRule)}
      </devtools-button>
      <div class="learn-more-row">
        <devtools-link
            href="https://goo.gle/devtools-override"
            class="link"
            jslogContext=${"learn-more"}>${h(d.learnMore)}</devtools-link>
      </div>
    `,this.#t,{host:this}),this.#r){let e=null;this.#r.headerIndex?e=this.#t.querySelector(`[data-block-index="${this.#r.blockIndex}"][data-header-index="${this.#r.headerIndex}"] .header-name`):e=this.#t.querySelector(`[data-block-index="${this.#r.blockIndex}"] .apply-to`),e&&e.focus(),this.#r=null}}#x(e,t){return l`
      <div class="row" data-block-index=${t}
           jslog=${o.treeItem(e==="*"?e:void 0).track({resize:!0})}>
        <div>${p.i18n.lockedString("Apply to")}</div>
        <div class="separator">:</div>
        ${this.#d(e,"apply-to")}
        <devtools-button
        title=${h(d.removeBlock)}
        .size=${a.Button.Size.SMALL}
        .iconName=${"bin"}
        .iconWidth=${"14px"}
        .iconHeight=${"14px"}
        .variant=${a.Button.Variant.ICON}
        .jslogContext=${"headers-view.remove-apply-to-section"}
        class="remove-block inline-button"
      ></devtools-button>
      </div>
    `}#k(e,t,r){return l`
      <div class="row padded" data-block-index=${t} data-header-index=${r}
           jslog=${o.treeItem(e.name).parent("headers-editor-row-parent").track({resize:!0})}>
        ${this.#d(e.name,"header-name red",!0)}
        <div class="separator">:</div>
        ${this.#d(e.value,"header-value")}
        <devtools-button
          title=${h(d.addHeader)}
          .size=${a.Button.Size.SMALL}
          .iconName=${"plus"}
          .variant=${a.Button.Variant.ICON}
          .jslogContext=${"headers-view.add-header"}
          class="add-header inline-button"
        ></devtools-button>
        <devtools-button
          title=${h(d.removeHeader)}
          .size=${a.Button.Size.SMALL}
          .iconName=${"bin"}
          .variant=${a.Button.Variant.ICON}
          ?hidden=${!this.#f(t,r)}
          .jslogContext=${"headers-view.remove-header"}
          class="remove-header inline-button"
        ></devtools-button>
      </div>
    `}#d(e,t,r){let i=r?o.key():o.value();return l`<span jslog=${i.track({change:!0,keydown:"Enter|Escape|Tab",click:!0})}
                              contenteditable="true"
                              class="editable ${t}"
                              tabindex="0"
                              .innerText=${c.Directives.live(e)}></span>`}};o.registerParentProvider("headers-editor-row-parent",s=>{for(;s.previousElementSibling?.classList?.contains("padded");)s=s.previousElementSibling;return s.previousElementSibling||void 0});customElements.define("devtools-sources-headers-view",u);export{H as HeadersView};
//# sourceMappingURL=components.js.map
