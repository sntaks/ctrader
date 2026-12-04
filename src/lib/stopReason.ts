import type { StopReason } from "./bindings";

export const stopWording: Record<StopReason, (profit: number | null) => string> = {
  user: () => "Session stopped",
  takeProfit: (profit) => `Take profit reached: ${(profit ?? 0) > 0 ? "+" : ""}${(profit ?? 0).toFixed(2)}`,
  stopLoss: () => "Stop loss reached",
  maxTrades: () => "Max trades reached",
  maxWins: () => "Max wins reached",
  maxLosses: () => "Max losses reached",
  maxMartingale: () => "Martingale limit reached",
  connectionLost: () => "Connection lost",
};

/** A recorded session end: a stop reason, or `appClosed` for a session the app closed mid-run. */
export function sessionEndWording(code: string, profit: number | null): string {
  if (code === "appClosed") return "App closed";
  return code in stopWording ? stopWording[code as StopReason](profit) : code;
}
