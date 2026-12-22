<script lang="ts">
  // Hosts one the upstream UI feature view (settings, notes, tasks, assist) as a full
  // Aries page. It does what BrowserApp.svelte does for theme and language and
  // nothing else: Aries owns the window, tabs and sidebar.
  import "$styles/global.css";
  import "$styles/aries-theme.css";
  import { onMount } from "svelte";
  import { installCloseService } from "$shared/lib/close";
  import { theme } from "$domain/appearance";
  import { operations } from "$domain/operations";
  import { preferences } from "$domain/preferences";
  import { tabs } from "$domain/tabs";
  import { applyLanguage } from "$shared/lib/locale.svelte";
  import LazyView from "$shared/ui/LazyView";
  import RenderBoundary from "$shared/ui/RenderBoundary";
  import * as m from "$shared/i18n/messages";
  import { loadSettings, SettingsNavigation } from "$features/settings";
  import * as settingsState from "$features/settings/lib/settings-state.svelte";
  import { loadNotesPage } from "$features/notes";
  import { loadTasksPage } from "$features/tasks";
  import { loadToolSlot } from "$features/tools";
  import { loadHistoryPage } from "$features/history";
  import { loadBookmarksPanel } from "$features/bookmarks";
  import LibraryPages from "./LibraryPages.svelte";
  import { keymap } from "$domain/keymap";

  let { page }: { page: string } = $props();

  $effect(() => void applyLanguage(preferences.value("ui.language")));
  $effect(() => {
    theme.applyUiPreferences(
      preferences.value("ui.accent"),
      preferences.value("ui.reduce-motion") === "true",
    );
  });
  $effect(() => {
    theme.applyCustomization({
      theme: preferences.value("ui.theme"),
      custom: preferences.value("ui.theme-custom"),
      level: preferences.value("ui.theme-contrast"),
      contrast: preferences.value("ui.contrast") === "true",
      font: preferences.value("ui.font"),
      fontSize: preferences.value("ui.font-size"),
      codeFont: preferences.value("ui.code-font"),
    });
  });

  let profile = $derived(tabs.profile()?.id ?? "default");

  onMount(installCloseService);
  onMount(() => {
    void theme.init();
    void preferences.init();
    void operations.init();
    // aries-bridge.js answers tabs_bootstrap with a one-profile projection so
    // stores that read the active profile have one.
    void tabs.init();
    // Keyboard settings and the shortcut hints read the keymap.
    void keymap.init();
    // aries://settings/#privacy opens the privacy section.
    if (page === "settings") {
      const section = decodeURIComponent(location.hash.replace(/^#/u, ""));
      if (section) settingsState.handleNativeSection(`settings.section.${section}`);
    }
  });
  const noop = () => {};
  let bookmarkQuery = $state("");
</script>

<div class="aries-page" data-aries-page={page}>
  <RenderBoundary title={m.surface_render_failed()} retryLabel={m.surface_retry()}>
    {#if page === "settings"}
      <aside class="aries-settings-nav"><SettingsNavigation /></aside>
      <main class="aries-settings-body">
        <LazyView
          loader={loadSettings}
          loadingLabel={m.surface_loading()}
          failureLabel={m.surface_render_failed()}
          retryLabel={m.surface_retry()}
          >{#snippet children(View)}<View />{/snippet}</LazyView
        >
      </main>
    {:else if page === "notes"}
      <main class="aries-body">
        {#key profile}<LazyView
            loader={loadNotesPage}
            loadingLabel={m.surface_loading()}
            failureLabel={m.surface_render_failed()}
            retryLabel={m.surface_retry()}
            >{#snippet children(View)}<View {profile} onclose={noop} />{/snippet}</LazyView
          >{/key}
      </main>
    {:else if page === "tasks"}
      <main class="aries-body">
        <LazyView
          loader={loadTasksPage}
          loadingLabel={m.surface_loading()}
          failureLabel={m.surface_render_failed()}
          retryLabel={m.surface_retry()}
          >{#snippet children(View)}<View />{/snippet}</LazyView
        >
      </main>
    {:else if page === "assist"}
      <main class="aries-body">
        <LazyView
          loader={loadToolSlot}
          loadingLabel={m.surface_loading()}
          failureLabel={m.surface_render_failed()}
          retryLabel={m.surface_retry()}
          >{#snippet children(View)}<View tool="ai" {profile} onclose={noop} />{/snippet}</LazyView
        >
      </main>
    {:else if page === "history"}
      <main class="aries-body">
        <LazyView
          loader={loadHistoryPage}
          loadingLabel={m.surface_loading()}
          failureLabel={m.surface_render_failed()}
          retryLabel={m.surface_retry()}
          >{#snippet children(View)}<View />{/snippet}</LazyView
        >
      </main>
    {:else if page === "bookmarks"}
      <main class="aries-body">
        <input
          class="aries-search"
          type="search"
          placeholder="Search bookmarks"
          bind:value={bookmarkQuery}
        />
        {#key profile}<LazyView
            loader={loadBookmarksPanel}
            loadingLabel={m.surface_loading()}
            failureLabel={m.surface_render_failed()}
            retryLabel={m.surface_retry()}
            >{#snippet children(View)}<View {profile} query={bookmarkQuery} />{/snippet}</LazyView
          >{/key}
      </main>
    {:else if page === "library" || page === "time" || page === "extensions"}
      <LibraryPages {page} />
    {/if}
  </RenderBoundary>
</div>

<style>
  .aries-page {
    display: flex;
    height: 100vh;
    width: 100vw;
    overflow: hidden;
    background: var(--aries-ground, transparent);
  }
  .aries-settings-nav {
    flex: 0 0 15rem;
    overflow-y: auto;
    padding: 1rem 0.5rem;
  }
  .aries-search {
    box-sizing: border-box;
    width: calc(100% - 2rem);
    margin: 1rem 1rem 0;
    padding: 0.5rem 0.75rem;
    border: 1px solid var(--border, #8884);
    border-radius: 10px;
    background: transparent;
    color: inherit;
  }
  .aries-settings-body,
  .aries-body {
    flex: 1 1 auto;
    min-width: 0;
    overflow: auto;
  }
</style>
