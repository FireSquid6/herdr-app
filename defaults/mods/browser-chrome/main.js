// Trusted, globally selected browser chrome. Clone this mod and select it with
// settings.json's browser_chrome; the page is only a native composition slot.
import { View, div, svg, image } from "gpui-kit";
import { h_flex, v_flex, Button, InputState, Input } from "gpui-base";
import { BrowserPage, BrowserTabHandle } from "herdr-browser";
import { browserState, props, focused, theme, run, nextCommand } from "herdr";

const address = url => url === "about:blank" ? "" : (url ?? "");

export default class BrowserChrome extends View {
  init(_props, cx) {
    const state = (props()?.pane ? browserState(props().pane) : null);
    this.input = InputState.new({ value: address(state?.url), placeholder: "Search or enter address" });
    this.input.set_context_menu_enabled(state?.available === false || state?.remote === true || state?.url === "about:blank");
    this.input.on("submit", () => run("browser.navigate", { pane: props().pane, url: this.input.value() }));
    this.pressedTab = null;
    this.tabViewportWidth = 0;
    this.editing = false;
    this.input.on("focus", (_e, cx) => { this.editing = true; cx.notify(); });
    this.input.on("blur", (_e, cx) => { this.editing = false; cx.notify(); });
    cx.spawn(async cx => {
      for (;;) {
        const command = await nextCommand();
        if (command === "focus_address") {
          // Delivery is asynchronous: the owner may have been hidden or left
          // since the request was queued. Never focus an inactive pane's input.
          if (focused()?.pane !== props().pane) continue;
          this.input.focus();
          this.input.set_selected_range({ start: 0, end: this.input.value().length });
        } else if (command === "navigated") {
          const current = props()?.pane ? browserState(props().pane) : null;
          this.input.set_context_menu_enabled(current?.available === false || current?.remote === true || current?.url === "about:blank");
          this.input.set_value(address(current?.url));
        }
        cx.notify();
      }
    });
  }
  button(id, icon, title, enabled, action) {
    const t = theme();
    const button = Button.new(id).size(28).flex_none().rounded(6).text_color(t.muted)
      .accessibility_label(title).tooltip(title).disabled(!enabled).opacity(enabled ? 1 : 0.35)
      .focus(s => s.bg(t.selected)).hover(s => s.bg(t.hover).text_color(t.foreground))
      .child(icon === "plus" ? "+" : icon === "devtools" ? "‹/›" : svg(icon === "refresh" ? "frame/settings/refresh.svg" : `mods/workspace-chrome/${icon}.svg`).size(15));
    return enabled ? button.on_click(action) : button;
  }
  contextMenu(s) {
    const menu = s.context;
    if (!menu) return null;
    const address = menu.source === "address";
    const item = (id, label, action) => Button.new(`browser-context-${id}`).role("menu_item")
      .accessibility_label(label).px(12).py(7).justify_start()
      .focus(el => el.bg(theme().selected)).hover(el => el.bg(theme().hover))
      .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
      .on_click(() => {
        // Keep the exact UTF-16 selection the address menu was opened for.
        // Do not restore a stale range into text edited while the menu was up.
        if (address && action !== "dismiss") {
          const range = this.input.selected_range();
          const snapshot = this.addressMenu;
          if (!snapshot || snapshot.owner !== s.owner || snapshot.value !== this.input.value()
              || snapshot.start !== range.start || snapshot.end !== range.end) action = "dismiss";
        }
        run("browser.context_action", { pane: s.pane, token: menu.token, action });
      }).child(label);
    const rows = [];
    if (!address && menu.link) {
      rows.push(item("open-link", "Open link", "open_link"));
      if (s.can_open_link_in_tab) rows.push(item("open-link-new-tab", "Open link in new browser tab", "open_link_new_tab"));
      rows.push(item("copy-link", "Copy link address", "copy_link"));
    }
    const editingAllowed = address || s.clipboard_available === true;
    if (editingAllowed && menu.can_copy) rows.push(item("copy", "Copy", "copy"));
    if (editingAllowed && menu.editable && menu.can_cut) rows.push(item("cut", "Cut", "cut"));
    if (editingAllowed && menu.editable && menu.can_paste) rows.push(item("paste", "Paste", "paste"));
    if (!editingAllowed) rows.push(div().id("browser-context-clipboard-unavailable").px(12).py(7).text_color(theme().muted).child("Page clipboard unavailable"));
    rows.push(item("select-all", "Select all", "select_all"));
    if (!address) {
      if (s.can_back) rows.push(item("back", "Back", "back"));
      if (s.can_forward) rows.push(item("forward", "Forward", "forward"));
      rows.push(item("reload", "Reload", "reload"));
    }
    return v_flex().id("browser-context-menu").role("menu").accessibility_label(address ? "Address actions" : "Page actions")
      .absolute().top(address ? 42 : 80).right(8).w(240)
      .bg(theme().chrome).border_1().border_color(theme().border).rounded(8).py(4)
      .on_mouse_down_out(() => run("browser.context_action", { pane: s.pane, token: menu.token, action: "dismiss" }))
      .children(rows);
  }
  moveTabMenu(s) {
    const close = (_e, cx) => { this.moveTab = null; cx.notify(); };
    return v_flex().id("browser-move-tab-menu").absolute().top(76).right(5).w(240)
      .bg(theme().chrome).border_1().border_color(theme().border).rounded(8)
      .on_mouse_down_out(close)
      .child(div().px(12).py(7).text_color(theme().muted).child("Move Tab to Browser Pane"))
      .child(v_flex().id("browser-move-tab-targets").max_h(200).overflow_y_scrollbar()
        .children(s.move_targets.map(([target, label]) => div().id(target).px(12).py(7).cursor_pointer()
          .truncate().hover(el => el.bg(theme().hover)).on_click((e, cx) => {
            const tab = this.moveTab;
            close(e, cx);
            if (tab) run("browser.tab.move_to_pane", { pane: s.pane, tab, target });
          }).child(label))));
  }
  tab(s, tab, index, width) {
    const t = theme();
    const title = tab.url === "about:blank" ? "New tab" : (tab.title || tab.url || "New tab");
    const selected = tab.id === s.selected_tab;
    return h_flex().id(`browser-tab-${tab.id}`).w(width).min_w(90).flex_shrink(0)
      .h(29).px(4).gap(3).items_center().rounded(6).bg(selected ? t.raised : t.chrome)
      .when(!s.can_drag_tabs, el => el
        .on_mouse_down("left", () => { this.pressedTab = tab.id; })
        .on_mouse_up("left", (_e, cx) => {
          const from = this.pressedTab; this.pressedTab = null;
          cx.stop_propagation();
          if (!s.closed && from && from !== tab.id) run("browser.tab.move", { pane: s.pane, tab: from, index });
        }))
      .child(h_flex().id(`browser-tab-label-${tab.id}`).relative().h_full().flex_1().min_w(0).gap(5).px(4).items_center().rounded(4)
        .text_size(12).role("tab").aria_selected(selected)
        .accessibility_label(tab.loading ? `${title}, loading` : title)
        .when(!s.closed, el => el.tab_index(0).focus(s => s.bg(t.selected))
          .on_click(() => run("browser.tab.select", { pane: s.pane, tab: tab.id })))
        .when(Boolean(tab.favicon), el => el.child(image(tab.favicon).size(14).flex_none()))
        .when(tab.loading, el => el.child(svg("mods/workspace-chrome/spinner.svg").size(12).flex_none().spin(900)))
        .child(div().flex_1().min_w(0).truncate().child(title))
        .when(s.can_drag_tabs === true, el => el.tooltip("Drag to move; drop at a pane edge to split")
          .child(BrowserTabHandle(s.pane, tab.id).absolute().inset_0())))
      .child(Button.new(`browser-tab-close-${tab.id}`).size(20).flex_none().rounded(4)
        .accessibility_label(`Close tab: ${title}`).disabled(s.closed).focus(s => s.bg(t.selected))
        .on_mouse_down("left", (_e, cx) => { cx.stop_propagation(); this.pressedTab = null; })
        .on_mouse_up("left", (_e, cx) => cx.stop_propagation())
        .on_click((_e, cx) => { cx.stop_propagation(); run("browser.tab.close", { pane: s.pane, tab: tab.id }); })
        .child(svg("mods/pane/close.svg").size(12)));
  }
  render() {
    const t = theme();
    const s = (props()?.pane ? browserState(props().pane) : null);
    if (!s) return div().child("Browser page unavailable");
    const action = name => () => run(`browser.${name}`, { pane: s.pane });
    const allowed = s.available !== false && !s.closed;
    const count = s.tabs?.length ?? 0;
    // The scrollbar's native content wrapper is auto-width/nonshrinking.
    // Give its tabs explicit widths based on the *outer* measured viewport,
    // rather than expecting shrink on that intrinsic-width content row.
    const gaps = Math.max(0, count - 1) * 3;
    const tabWidth = count ? Math.max(90, Math.min(180, ((this.tabViewportWidth || count * 180 + gaps) - gaps) / count)) : 180;
    return v_flex().id("browser-chrome").relative().size_full().min_h(0).bg(t.background).text_color(t.foreground)
      .child(h_flex().id("browser-tab-strip").flex_none().min_w(0).h(34).items_center().gap(3).bg(t.chrome)
        .on_mouse_up("left", () => { this.pressedTab = null; })
        .child(div().id("browser-tab-viewport").flex_1().min_w(0).h_full().overflow_hidden()
          .on_size_change((size, cx) => {
            if (this.tabViewportWidth !== size.width) { this.tabViewportWidth = size.width; cx.notify(); }
          })
          .child(h_flex().id("browser-tab-scroll").role("tab_list").accessibility_label("Browser tabs")
            .w_full().min_w(0).h_full().items_center().gap(3).overflow_x_scrollbar()
            .children((s.tabs ?? []).map((tab, index) => this.tab(s, tab, index, tabWidth)))))
        .child(this.button("browser-tab-new", "plus", "New tab", allowed, action("tab.new"))))
      .child(h_flex().id("browser-toolbar").role("toolbar").accessibility_label("Browser controls")
        .flex_none().p(6).gap(4).items_center().bg(t.chrome)
        .child(this.button("browser-back", "chevron-left", "Back", allowed && s.can_back, action("back")))
        .child(this.button("browser-forward", "chevron-right", "Forward", allowed && s.can_forward, action("forward")))
        .child(this.button("browser-reload-stop", s.loading ? "x" : "refresh", s.loading ? "Stop" : "Reload", allowed, action(s.loading ? "stop" : "reload")))
        // Shell mouse listeners attach only to plain elements, not opaque Input.
        .child(div().id("browser-address-context").flex_1().min_w(0)
          .when(allowed && !s.remote && s.url !== "about:blank", el => el.on_mouse_down("right", (_e, cx) => {
            cx.stop_propagation();
            this.input.focus();
            const range = this.input.selected_range();
            this.addressMenu = { owner: s.owner, value: this.input.value(), ...range };
            run("browser.address_context", { pane: s.pane, owner: s.owner, selection: range.start !== range.end });
          }))
          .child(Input.new(this.input).id("browser-address").accessibility_label("Search or enter address")
            .w_full().min_w(0).h(30).px(10).rounded(8)
            .border_1().border_color(this.editing ? t.accent : t.border).bg(t.input).text_color(t.foreground).text_size(13)))
        .when(Boolean(s.move_targets?.length), el => el.child(this.button("browser-tab-move-pane", "panel-right", "Move Tab to Browser Pane", allowed,
          (_e, cx) => { this.moveTab = s.selected_tab; cx.notify(); })))
        .child(this.button("browser-tab-reopen", "clock", s.can_reopen_tab ? "Reopen Closed Tab" : "No recently closed tabs to reopen", allowed && s.can_reopen_tab, action("tab.reopen")))
        .when(allowed && !s.remote && !s.error && s.owner && s.url !== "about:blank", el => el
          .child(this.button("browser-devtools", "devtools", "DevTools (local tab)", true,
            () => run("browser.devtools", { pane: s.pane, tab: s.selected_tab }))))
        .child(this.button("browser-pane-menu", "layers", "Pane menu", true,
          () => run("pane.menu", { pane: s.pane })))
        .when(s.loading, el => el.child(div().id("browser-loading").role("status").accessibility_label("Page loading")
          .tooltip("Loading…").child(svg("mods/workspace-chrome/spinner.svg").size(14).flex_none().text_color(t.accent).spin(900)))))
      .child(div().flex_none().px(10).py(4).text_size(11).text_color(t.dim)
        .child(`Workspace: ${s.workspace} · ${s.remote ? `Remote networking · localhost is ${s.remote_machine || "the remote machine"}` : "Local networking · localhost is this computer"}`))
      .when(Boolean(s.error), el => el.child(div().p(12).text_size(13).child(s.error)))
      .when(Boolean(s.clipboard_error), el => el.child(div().id("browser-clipboard-error").px(10).py(4)
        .text_size(11).text_color(t.muted).child(`Clipboard: ${s.clipboard_error}`)))
      .child(div().flex_1().min_h(0).overflow_hidden().child(BrowserPage(s.pane)))
      .when(Boolean(s.context), el => el.child(this.contextMenu(s)))
      .when(Boolean(this.moveTab && s.move_targets?.length && s.tabs?.some(tab => tab.id === this.moveTab)), el => el.child(this.moveTabMenu(s)));
  }
}
