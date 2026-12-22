<script lang="ts">
  // One on/off setting that Aries keeps in settings.json, read and written
  // through setting_get / setting_set (browser/aries/src/internal_pages.rs).
  // Used for options that are read once at start, so the row says so.
  import { onMount } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import SettingsRow from "$shared/ui/SettingsRow";
  import Switch from "$shared/ui/Switch";

  let {
    settingKey,
    title,
    description,
  }: { settingKey: string; title: string; description: string } = $props();

  let on = $state(false);
  let ready = $state(false);
  let restart = $state(false);
  let error = $state<string | null>(null);

  const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

  onMount(async () => {
    try {
      on = (await invoke<string | null>("setting_get", { key: settingKey })) === "true";
    } catch (e) {
      error = message(e);
    }
    ready = true;
  });

  async function change(next: boolean) {
    try {
      await invoke("setting_set", { key: settingKey, value: String(next) });
      on = next;
      restart = true;
      error = null;
    } catch (e) {
      error = message(e);
    }
  }
</script>

<SettingsRow
  title={title}
  description={restart ? `${description} Applies after you restart Aries.` : description}
  settingId={settingKey}
>
  <Switch label={title} labelHidden checked={on} disabled={!ready} onchange={(next) => void change(next)} />
</SettingsRow>
{#if error}<p class="toggle-error" role="alert">{error}</p>{/if}

<style>
  .toggle-error {
    margin: 0 18px 12px;
    font-size: var(--text-label);
    color: var(--color-danger, #c0392b);
  }
</style>
