/** Time only for today; older moments get their date too. */
export function dayTime(ms: number | null) {
  if (!ms) return "";
  const at = new Date(ms);
  return at.toDateString() === new Date().toDateString()
    ? at.toLocaleTimeString()
    : at.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

/** Two decimals with an explicit plus for gains; empty when unknown. */
export const signedMoney = (n: number | null | undefined) => (n == null ? "" : `${n > 0 ? "+" : ""}${n.toFixed(2)}`);
