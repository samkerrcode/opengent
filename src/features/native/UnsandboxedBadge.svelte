<script lang="ts">
  // Shown wherever commands can run without a sandbox: on `run_command` tool cards, in the
  // ⚒ Tools menu and in Settings. Rust decides whether a sandbox exists (`sandbox.enforced`).
  let { title = "Commands run with your account's full permissions: folder limits and network rules don't apply to them." }: { title?: string } = $props();
</script>

<span class="badge" {title}>Not sandboxed</span>

<style>
  .badge {
    flex: none;
    font-size: 10px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    border: 1px solid var(--danger);
    border-radius: var(--radius-sm);
    padding: 0 4px;
    color: var(--danger);
    white-space: nowrap;
  }
</style>
