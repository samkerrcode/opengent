<script lang="ts">
  import { commands, describeError, type GitIdentity } from "$lib/ipc/commands";
  import Switch from "$lib/components/Switch.svelte";

  // Who commands' git commits are authored by: the app (`author` null) or a name and email
  // the user enters here or fills in from their own git settings. Rust checks both values
  // when they're saved and says why it refuses them.
  let {
    author,
    onsave,
  }: {
    author: GitIdentity | null;
    /** Stores the author (null = the app's own); rejects with Rust's reason. */
    onsave: (author: GitIdentity | null) => Promise<unknown>;
  } = $props();

  // The form is open while an author is saved, or the user just turned the switch on.
  let choosing = $state(false);
  let name = $state("");
  let email = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);
  let note = $state<string | null>(null);
  const open = $derived(author !== null || choosing);
  // The fields follow what's saved (on open, and after each save).
  $effect(() => {
    name = author?.name ?? "";
    email = author?.email ?? "";
  });
  const changed = $derived(name.trim() !== (author?.name ?? "") || email.trim() !== (author?.email ?? ""));

  async function run(p: () => Promise<unknown>) {
    busy = true;
    error = null;
    note = null;
    try {
      await p();
    } catch (e) {
      error = describeError(e);
    } finally {
      busy = false;
    }
  }

  function toggle(on: boolean) {
    error = null;
    note = null;
    if (on) {
      choosing = true;
    } else {
      choosing = false;
      name = author?.name ?? "";
      email = author?.email ?? "";
      if (author) void run(() => onsave(null));
    }
  }

  function save(e: SubmitEvent) {
    e.preventDefault();
    void run(async () => {
      await onsave({ name: name.trim(), email: email.trim() });
      choosing = false;
    });
  }

  function useGitSettings() {
    void run(async () => {
      const found = await commands.readGitIdentity();
      if (found.name) name = found.name;
      if (found.email) email = found.email;
      if (!found.name || !found.email) {
        note = found.name || found.email
          ? `Your git settings have no ${found.name ? "email" : "name"}; enter it here.`
          : "Your git settings have no name or email.";
      }
    });
  }
</script>

<div class="author">
  <Switch checked={open} onchange={toggle} disabled={busy}>Author commits as me</Switch>
  {#if open}
    <form class="form" onsubmit={save}>
      <input type="text" bind:value={name} placeholder="Name" aria-label="Git author name" disabled={busy} maxlength="100" autocomplete="off" spellcheck="false" />
      <input type="email" bind:value={email} placeholder="Email" aria-label="Git author email" disabled={busy} maxlength="254" autocomplete="off" spellcheck="false" autocapitalize="off" />
      <div class="actions">
        <button type="button" class="btn-ghost btn-sm" disabled={busy} onclick={useGitSettings} title="Fill in the name and email from your own git settings (user.name and user.email)">Use my git settings</button>
        <button type="submit" class="btn-primary btn-sm" disabled={busy || !changed || !name.trim() || !email.trim()}>Save</button>
      </div>
    </form>
  {/if}
  {#if note}<p class="hint">{note}</p>{/if}
  {#if error}<p class="err" role="alert">{error}</p>{/if}
</div>

<style>
  .author {
    flex: 1;
    display: grid;
    gap: 6px;
    min-width: 0;
  }
  .form {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: 6px;
  }
  .actions {
    grid-column: 1 / -1;
    display: flex;
    justify-content: flex-end;
    gap: 6px;
  }
  input {
    min-width: 0;
    padding: 3px 6px;
    font-size: 12px;
  }
  .hint,
  .err {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.4;
  }
  .hint {
    color: var(--fg-faint);
  }
  .err {
    color: var(--danger);
  }
</style>
