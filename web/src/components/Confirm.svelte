<script lang="ts">
  // The app's own confirm dialog, for Windows (lib/api.ts, confirmAction).
  import { confirmation } from '../lib/confirm.svelte';

  // Tab, Enter, Space and Escape work the dialog. No other key reaches the page's shortcuts or the WebView's own.
  function onKey(e: KeyboardEvent) {
    e.stopPropagation();
    if (!e.altKey && !['Tab', 'Enter', ' ', 'Escape'].includes(e.key)) e.preventDefault();
  }
</script>

{#if confirmation.open}
  {@const q = confirmation.open}
  <!-- Its buttons close it, so the focus goes back to what opened it. Closing it any other way (Escape) is a no. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <dialog
    role="alertdialog"
    aria-labelledby="confirm-title"
    aria-describedby="confirm-body"
    onclose={(e) => confirmation.answer(e.currentTarget.returnValue === 'yes')}
    onkeydown={onKey}
    {@attach (el) => el.showModal()}
  >
    <h2 id="confirm-title">{q.title}</h2>
    {#if q.body}<p id="confirm-body">{q.body}</p>{/if}
    <form method="dialog">
      <!-- First, so it has the focus and Enter changes nothing. -->
      <button class="btn sm">Cancel</button>
      <button class={['btn sm', q.tone]} value="yes">{q.ok}</button>
    </form>
  </dialog>
{/if}

<style>
  dialog {
    width: min(420px, calc(100vw - 32px));
    padding: 18px;
    border: none;
    border-radius: var(--r-lg);
    background: var(--bg);
    color: var(--ink);
    box-shadow: var(--shadow-sheet);
  }
  dialog::backdrop {
    background: var(--backdrop);
  }
  h2 {
    font-size: var(--t-md);
  }
  p {
    margin-top: 8px;
    font-size: var(--t-sm);
    color: var(--ink-2);
  }
  form {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 18px;
  }
</style>
