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

  form.error = null;
  form.fieldErrors = missingNumbers(form.settings);
  if (form.fieldErrors.length) {
    form.error = "Fix the highlighted settings to start.";
    return;
  }

  form.starting = true;
  try {
    const settings = $state.snapshot(form.settings);
    // Only Just Follow reads it; the backend still needs a number.
    if (settings.followMode !== "justFollow" && !Number.isFinite(settings.maxOpenTrades)) settings.maxOpenTrades = 3;
    await commands.startSession(settings);
  } catch (e) {
    const fields = (e as { fields?: FieldError[] }).fields ?? [];
    form.fieldErrors = fields;
    form.error = fields.length ? "Fix the highlighted settings to start." : errorMessage(e);
  } finally {
    form.starting = false;
  }
}

/** Required numbers left empty: the backend cannot even receive a missing number, so report them here. */
function missingNumbers(settings: SessionSettings): FieldError[] {
  const stake = settings.stake;
  const required: [string, unknown][] = [
    ["stake.stake", stake.stake],
    ["stake.maxStake", stake.maxStake],
    ["stake.multiplier", stake.multiplier],
    ["stake.martingaleAfter", stake.martingaleAfter],
    ["stake.maxMartingale", stake.maxMartingale],
    ["stake.maxCompound", stake.maxCompound],
  ];
  if (settings.followMode === "justFollow") required.push(["maxOpenTrades", settings.maxOpenTrades]);
  return required
    .filter(([, value]) => typeof value !== "number" || !Number.isFinite(value))
    .map(([field]) => ({ field, message: "Enter a number." }));
}

/** Empty number inputs mean "off". */
export function optionalNumber(value: string): number | null {
  return value.trim() === "" ? null : Number(value);
}
