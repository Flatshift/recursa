// The question the app's own confirm dialog is asking (components/Confirm.svelte), where the system's isn't used.

interface Open {
  title: string;
  body: string;
  ok: string;
  tone: 'danger' | 'primary';
  answer: (yes: boolean) => void;
}

class Confirmation {
  open = $state<Open | null>(null);

  /** Ask, with the message's first sentence as the title, whatever a quoted name in it holds. A second question while one is open gets a no. */
  ask(message: string, ok: string, tone: Open['tone']): Promise<boolean> {
    if (this.open) return Promise.resolve(false);
    const [, title, body] = /^((?:“[^”]*”|[^“])*?[.?])\s+(.*)$/s.exec(message) ?? [, message, ''];
    return new Promise((answer) => (this.open = { title, body, ok, tone, answer }));
  }

  answer(yes: boolean) {
    const o = this.open;
    this.open = null;
    o?.answer(yes);
  }
}

export const confirmation = new Confirmation();
