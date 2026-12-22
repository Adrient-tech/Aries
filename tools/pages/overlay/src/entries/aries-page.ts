// One entry for every Aries internal page. The page name comes from the
// <html data-aries-page> attribute set in each page's html file.
import { flushSync, mount } from "svelte";

const page = document.documentElement.dataset.ariesPage ?? "settings";
const target = document.getElementById("root");

async function start() {
  if (!(target instanceof HTMLElement)) throw new Error("page root is unavailable");
  if (page === "onboarding") {
    const { default: App } = await import("$app/onboarding/OnboardingApp.svelte");
    mount(App, { target });
  } else {
    const { default: App } = await import("$app/aries/AriesPage.svelte");
    mount(App, { target, props: { page } });
  }
  flushSync();
}

start().catch((error) => console.error("aries page initialization failed", error));
