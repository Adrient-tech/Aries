<script lang="ts">
  // Aries replaces the upstream UI's paid Account page with Sync (W19). Aries has no
  // account: a sync chain is made from a 24-word code or a QR code and every
  // record is end-to-end encrypted (engine/net/aries-sync). This page talks to
  // browser/aries/src/page_commands/account.rs through the sync_* commands.
  import { onMount } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import Button from "$shared/ui/Button";
  import Field from "$shared/ui/Field";
  import SettingsGroup from "$shared/ui/SettingsGroup";
  import SettingsRow from "$shared/ui/SettingsRow";
  import Switch from "$shared/ui/Switch";

  type TypeView = { id: string; label: string; enabled: boolean; available: boolean };
  type View = {
    connected: boolean;
    removed: boolean;
    chain: string | null;
    device_id: string;
    device_name: string;
    server: string;
    syncing: boolean;
    last_sync_unix: number | null;
    last_error: string | null;
    code_storage: string | null;
    types: TypeView[];
  };
  type Device = {
    id: string;
    name: string;
    platform: string;
    app_version: string;
    last_seen: string | null;
    current: boolean;
  };
  type Code = { words: string; qr_svg: string; qr_expires_in: number };

  let view = $state<View | null>(null);
  let devices = $state<Device[]>([]);
  let code = $state<Code | null>(null);
  let joinText = $state("");
  let busy = $state<string | null>(null);
  let error = $state<string | null>(null);
  let confirmDestroy = $state(false);
  let timer: ReturnType<typeof setInterval> | undefined;

  const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

  async function run<T>(name: string, job: () => Promise<T>): Promise<T | undefined> {
    busy = name;
    error = null;
    try {
      return await job();
    } catch (e) {
      error = message(e);
    } finally {
      busy = null;
    }
  }

  async function refresh() {
    try {
      view = await invoke<View>("sync_state");
      if (view.connected && view.chain) await loadDevices();
    } catch (e) {
      error = message(e);
    }
  }

  async function loadDevices() {
    try {
      devices = await invoke<Device[]>("sync_devices");
    } catch {
      devices = [];
    }
  }

  onMount(() => {
    void refresh();
    // While a round runs the status line should settle on its own.
    timer = setInterval(async () => {
      try {
        view = await invoke<View>("sync_state");
      } catch {
        // The page server may be restarting; the next tick tries again.
      }
    }, 3000);
    return () => clearInterval(timer);
  });

  async function start() {
    const made = await run("start", () => invoke<Code>("sync_start"));
    if (made) code = made;
    await refresh();
  }

  async function join() {
    const input = joinText.trim();
    if (!input) return;
    const result = await run("join", () => invoke<View>("sync_join", { code: input }));
    if (result) {
      joinText = "";
      code = null;
    }
    await refresh();
  }

  async function showCode() {
    const shown = await run("code", () => invoke<Code>("sync_show_code"));
    if (shown) code = shown;
  }

  async function toggle(type: TypeView, enabled: boolean) {
    const next = await run("type", () => invoke<View>("sync_set_enabled", { id: type.id, enabled }));
    if (next) view = next;
  }

  async function removeDevice(id: string) {
    await run("remove", () => invoke("sync_remove_device", { id }));
    await loadDevices();
  }

  async function syncNow() {
    await run("now", () => invoke("sync_now"));
    await refresh();
  }

  async function leave() {
    await run("leave", () => invoke("sync_leave"));
    code = null;
    devices = [];
    await refresh();
  }

  async function destroy() {
    confirmDestroy = false;
    await run("destroy", () => invoke("sync_destroy_chain"));
    code = null;
    devices = [];
    await refresh();
  }

  function when(unix: number | null): string {
    return unix ? new Date(unix * 1000).toLocaleString() : "not yet";
  }
</script>

{#if !view}
  <p class="note" role="status">Loading sync…</p>
{:else if view.connected}
  <SettingsGroup
    title="Sync"
    description="Your data is encrypted on this device before it is sent. Adrient cannot read it, and nobody can recover the sync code for you."
  >
    <SettingsRow
      title="Sync is on"
      description={view.syncing
        ? "Syncing now…"
        : `Last synced: ${when(view.last_sync_unix)}. Chain ${view.chain ?? ""}…`}
    >
      <Button size="compact" pending={busy === "now" || view.syncing} onclick={() => void syncNow()}
        >Sync now</Button
      >
    </SettingsRow>
    <SettingsRow
      title="Sync code"
      description={view.code_storage === "keyring"
        ? "Stored in your desktop keyring. Show it to add another device."
        : "Stored in a private file (no desktop keyring was found). Show it to add another device."}
    >
      <Button size="compact" pending={busy === "code"} onclick={() => void showCode()}
        >Show code</Button
      >
    </SettingsRow>
  </SettingsGroup>

  {#if view.last_error}<p class="note" data-tone="error" role="alert">{view.last_error}</p>{/if}

  {#if code}
    {@render codeCard(code)}
  {/if}

  <SettingsGroup title="What to sync">
    {#each view.types as type (type.id)}
      <SettingsRow
        title={type.label}
        description={type.available ? undefined : "Not available in this version yet."}
      >
        <Switch
          label={type.label}
          labelHidden
          checked={type.enabled}
          disabled={busy === "type"}
          onchange={(on) => void toggle(type, on)}
        />
      </SettingsRow>
    {/each}
  </SettingsGroup>

  <SettingsGroup title="Devices">
    {#each devices as device (device.id)}
      <SettingsRow
        title={device.name + (device.current ? " (this device)" : "")}
        description={[device.platform, device.app_version, device.last_seen && `seen ${device.last_seen}`]
          .filter(Boolean)
          .join(" · ")}
      >
        {#if !device.current}
          <Button
            size="compact"
            variant="danger"
            pending={busy === "remove"}
            onclick={() => void removeDevice(device.id)}>Remove</Button
          >
        {/if}
      </SettingsRow>
    {:else}
      <SettingsRow title="No devices to show" description="The device list could not be loaded.">
        <Button size="compact" onclick={() => void loadDevices()}>Try again</Button>
      </SettingsRow>
    {/each}
  </SettingsGroup>

  <SettingsGroup title="Stop syncing">
    <SettingsRow
      title="Leave this chain"
      description="This device stops syncing and forgets the code. Your data stays here and on other devices."
    >
      <Button size="compact" pending={busy === "leave"} onclick={() => void leave()}>Leave</Button>
    </SettingsRow>
    <SettingsRow
      title="Delete the chain"
      description="Deletes every synced record from the server. All devices stop syncing. Data on each device stays."
    >
      {#if confirmDestroy}
        <Button size="compact" variant="danger" pending={busy === "destroy"} onclick={() => void destroy()}
          >Yes, delete</Button
        >
        <Button size="compact" variant="ghost" onclick={() => (confirmDestroy = false)}>Cancel</Button>
      {:else}
        <Button size="compact" variant="danger" onclick={() => (confirmDestroy = true)}>Delete…</Button>
      {/if}
    </SettingsRow>
  </SettingsGroup>
{:else}
  {#if view.removed}
    <p class="note" data-tone="warning" role="alert">
      This device was removed from its sync chain, or the chain was deleted. Start a new chain or
      join one again.
    </p>
  {/if}

  {#if code}
    {@render codeCard(code)}
    <p class="note">Sync is starting. Keep these words: they are the only way to add devices.</p>
  {/if}

  <SettingsGroup
    title="Sync"
    description="No account needed. Sync bookmarks, passwords, tabs and more between your devices with a 24-word code. Data is end-to-end encrypted."
  >
    <SettingsRow
      title="Start a new sync chain"
      description="Makes a new 24-word code and a QR code. Write the words down: if you lose them, nobody can recover your synced data."
    >
      <Button variant="primary" size="compact" pending={busy === "start"} onclick={() => void start()}
        >Start sync</Button
      >
    </SettingsRow>
  </SettingsGroup>

  <SettingsGroup
    title="Join an existing chain"
    description="Type the 24 words, or paste the text of the QR code shown on your other device (it is valid for 10 minutes)."
  >
    <div class="join">
      <Field
        label="24 words or QR text"
        bind:value={joinText}
        placeholder="word1 word2 … or aries-sync:1:…"
        autocomplete="off"
        spellcheck={false}
        onkeydown={(e: KeyboardEvent) => {
          if (e.key === "Enter") void join();
        }}
      />
      <Button
        variant="primary"
        size="compact"
        pending={busy === "join"}
        disabled={!joinText.trim()}
        onclick={() => void join()}>Join</Button
      >
    </div>
  </SettingsGroup>

  {#if view.last_error && !view.removed}<p class="note" data-tone="error" role="alert">
      {view.last_error}
    </p>{/if}
{/if}

{#if error}<p class="note" data-tone="error" role="alert">{error}</p>{/if}

{#snippet codeCard(c: Code)}
  <SettingsGroup
    title="Your sync code"
    description="Anyone with these words can read your synced data. The QR code stops working after 10 minutes; the words do not."
  >
    <div class="code">
      <p class="words">{c.words}</p>
      <!-- The SVG is made by Aries (qrcode crate) from the code itself, not from page data. -->
      <div class="qr" aria-label="QR code with the sync code">{@html c.qr_svg}</div>
      <Button size="compact" variant="ghost" onclick={() => (code = null)}>Hide</Button>
    </div>
  </SettingsGroup>
{/snippet}

<style>
  .note {
    margin: 0 18px 24px;
    color: var(--color-muted);
    font-size: var(--text-label);
    line-height: 1.5;
  }

  .note[data-tone="error"] {
    color: var(--color-danger);
  }

  .note[data-tone="warning"] {
    color: var(--color-warning);
  }

  .join {
    display: flex;
    align-items: flex-end;
    gap: 12px;
    padding: 14px 18px;
  }

  .join :global(.ui-field) {
    flex: 1;
  }

  .code {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 14px;
    padding: 16px 18px;
  }

  .words {
    margin: 0;
    max-inline-size: 60ch;
    color: var(--color-text);
    font-family: var(--font-mono, monospace);
    font-size: var(--text-body);
    line-height: 1.7;
    word-spacing: 0.3em;
    user-select: all;
  }

  .qr {
    inline-size: 220px;
    background: #fff;
    border-radius: 8px;
    padding: 6px;
  }

  .qr :global(svg) {
    display: block;
    inline-size: 100%;
    block-size: auto;
  }
</style>
