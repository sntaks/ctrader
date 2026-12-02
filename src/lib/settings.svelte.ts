import { commands, type FieldError, type SessionSettings } from "./bindings";
import { errorMessage } from "./connections.svelte";
import { engine } from "./engine.svelte";

export const form = $state<{
  settings: SessionSettings | null;
  fieldErrors: FieldError[];
  error: string | null;
  starting: boolean;
}>({ settings: null, fieldErrors: [], error: null, starting: false });

export async function loadSettings() {
  form.settings = await commands.loadSettings();
}

export function fieldError(field: string) {
  return form.fieldErrors.find((e) => e.field === field)?.message;
}

export async function toggleSession() {
  if (!form.settings || form.starting) return;
  if (engine.snapshot.running) {
    await commands.stopSession();
    return;
  }

  form.starting = true;
  form.error = null;
  form.fieldErrors = [];
  try {
    await commands.startSession($state.snapshot(form.settings));
  } catch (e) {
    const fields = (e as { fields?: FieldError[] }).fields ?? [];
    form.fieldErrors = fields;
    form.error = fields.length ? "Fix the highlighted settings to start." : errorMessage(e);
  } finally {
    form.starting = false;
  }
}

/** Empty number inputs mean "off". */
export function optionalNumber(value: string): number | null {
  return value.trim() === "" ? null : Number(value);
}
