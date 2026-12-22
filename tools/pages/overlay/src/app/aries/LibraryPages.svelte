<script lang="ts">
  // The library pages that are not history or bookmarks: the Library hub, the
  // Time page and the Extensions page (a shell over the extension backend).
  // AriesPage.svelte renders this for page = "library" | "time" | "extensions".
  import { tabs } from "$domain/tabs";
  import LazyView from "$shared/ui/LazyView";
  import * as m from "$shared/i18n/messages";
  import { loadTimePage } from "$features/time";
  import { loadWebExtensionManager } from "$features/webext";

  let { page }: { page: "library" | "time" | "extensions" } = $props();

  let profile = $derived(tabs.profile()?.id ?? "default");

  type Bridge = { aries: { invoke: (cmd: string, args: object) => Promise<unknown> } };
  // The window opens the page: aries:// addresses cannot be opened from a page.
  const open = (id: string) => void (window as unknown as Bridge).aries.invoke("run_command", { id });

  const entries = [
    { id: "browser.history", title: "History", text: "Pages you visited, by day." },
    { id: "browser.bookmarks", title: "Bookmarks", text: "Pages you saved, in folders." },
    { id: "browser.downloads", title: "Downloads", text: "Files you downloaded." },
    { id: "browser.time", title: "Time", text: "Where your time went, site by site." },
    { id: "browser.extensions", title: "Extensions", text: "Add-ons installed in Aries." },
    { id: "browser.passwords", title: "Passwords", text: "Saved logins and passkeys." },
  ];
</script>

{#if page === "time"}
  <main class="aries-body">
    {#key profile}<LazyView
        loader={loadTimePage}
        loadingLabel={m.surface_loading()}
        failureLabel={m.surface_render_failed()}
        retryLabel={m.surface_retry()}
        >{#snippet children(View)}<View />{/snippet}</LazyView
      >{/key}
  </main>
{:else if page === "extensions"}
  <main class="aries-body">
    <LazyView
      loader={loadWebExtensionManager}
      loadingLabel={m.surface_loading()}
      failureLabel={m.surface_render_failed()}
      retryLabel={m.surface_retry()}
      >{#snippet children(View)}<View />{/snippet}</LazyView
    >
  </main>
{:else}
  <main class="aries-body library">
    <h1>Library</h1>
    <div class="grid">
      {#each entries as entry (entry.id)}
        <button type="button" class="card" onclick={() => open(entry.id)}>
          <strong>{entry.title}</strong>
          <span>{entry.text}</span>
        </button>
      {/each}
    </div>
  </main>
{/if}

<style>
  .library {
    padding: 2rem;
    overflow-y: auto;
  }
  h1 {
    margin: 0 0 1.25rem;
    font-size: 1.5rem;
    font-weight: 600;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(15rem, 1fr));
    gap: 0.75rem;
  }
  .card {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 0.25rem;
    padding: 1rem;
    border: 1px solid var(--border, #8884);
    border-radius: 0.9rem;
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .card:hover {
    background: var(--hover, #8881);
  }
  .card span {
    opacity: 0.7;
    font-size: 0.875rem;
  }
</style>
