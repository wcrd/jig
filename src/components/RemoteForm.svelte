<!-- Asks for a git remote's name and URL; `done` gets null if cancelled. -->
<script lang="ts">
  import { onMount } from "svelte";

  import { remoteLabel } from "../format";

  let {
    title,
    okLabel,
    name: initialName,
    url: initialUrl,
    pushUrl = null,
    taken,
    done,
  }: {
    title: string;
    okLabel: string;
    name: string;
    url: string;
    /** Where the remote pushes to, if that's set apart from its URL. */
    pushUrl?: string | null;
    /** Names other remotes have. */
    taken: string[];
    done: (value: { name: string; url: string } | null) => void;
  } = $props();

  let dialog: HTMLDialogElement;
  let nameInput: HTMLInputElement;
  let urlInput: HTMLInputElement;
  // svelte-ignore state_referenced_locally
  let name = $state(initialName);
  // svelte-ignore state_referenced_locally
  let url = $state(initialUrl);

  // The backend checks names fully; these are the mistakes worth catching as you type.
  const problem = $derived.by(() => {
    const n = name.trim();
    if (taken.includes(n)) return `There's already a remote called ${n}`;
    if (n === "git") return "jj keeps the name “git” for itself";
    if (/[\s/]/.test(n)) return "Names can't have spaces or slashes";
    return null;
  });
  const ready = $derived(!problem && name.trim() !== "" && url.trim() !== "");

  onMount(() => {
    dialog.showModal();
    // The name is usually right already.
    const first = name ? urlInput : nameInput;
    first.focus();
    first.select();
  });

  function keydown(event: KeyboardEvent) {
    // Enter would otherwise submit with the form's first button, Cancel.
    if (event.key !== "Enter") return;
    event.preventDefault();
    if (ready) dialog.close("ok");
    else if (!problem) (name.trim() ? urlInput : nameInput).focus();
  }
</script>

<dialog class="prompt remote" bind:this={dialog} onclose={() => done(dialog.returnValue === "ok" ? { name: name.trim(), url: url.trim() } : null)}>
  <form method="dialog">
    <div class="prompt-title">{title}</div>
    <label
      >Name<input name="name" spellcheck="false" autocapitalize="off" autocorrect="off" autocomplete="off" placeholder="origin" bind:this={nameInput} bind:value={name} onkeydown={keydown} /></label
    >
    <label
      >URL or folder<input
        name="url"
        spellcheck="false"
        autocapitalize="off"
        autocorrect="off"
        autocomplete="off"
        placeholder="git@github.com:owner/repo.git"
        bind:this={urlInput}
        bind:value={url}
        onkeydown={keydown}
      /></label
    >
    {#if pushUrl}<div class="muted remote-note">Pushes go to {remoteLabel(pushUrl)} instead. Changing the URL here doesn't change that.</div>{/if}
    {#if problem}<div class="remote-problem" role="alert">{problem}</div>{/if}
    <div class="prompt-buttons"><button value="cancel" formnovalidate>Cancel</button><button value="ok" class="primary" disabled={!ready}>{okLabel}</button></div>
  </form>
</dialog>
