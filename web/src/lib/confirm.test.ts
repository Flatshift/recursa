import { expect, test } from 'vitest';
import { confirmation } from './confirm.svelte';

const split = (message: string) => {
  confirmation.ask(message, 'Delete', 'danger');
  const { title, body } = confirmation.open!;
  confirmation.answer(false);
  return [title, body];
};

test('the first sentence is the title, and the rest is the body', () => {
  expect(split('Delete this run? Its results can’t be recovered.')).toEqual(['Delete this run?', 'Its results can’t be recovered.']);
  expect(split('Delete it?')).toEqual(['Delete it?', '']);
});

test('a full stop inside a quoted name does not end the title', () => {
  expect(split('Delete the saved list “St. Louis”?')).toEqual(['Delete the saved list “St. Louis”?', '']);
});
