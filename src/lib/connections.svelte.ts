import { commands, events, type ConnectionState, type Role } from "./bindings";

const empty = (role: Role): ConnectionState => ({
  role,
  status: "noToken",
  maskedToken: null,
  accountId: null,
  isDemo: null,
  currency: null,
  balance: null,
  message: null,
});

export const connections = $state<Record<Role, ConnectionState>>({
  master: empty("master"),
  follower: empty("follower"),
});

export async function watchConnections() {
  await events.connectionChanged.listen(({ payload }) => {
    connections[payload.role] = payload;
  });
  for (const state of await commands.connections()) connections[state.role] = state;
}

export function errorMessage(error: unknown): string {
  if (error && typeof error === "object" && "message" in error) return String(error.message);
  return String(error);
}

export function formatMoney(amount: number | null | undefined, currency: string | null | undefined) {
  if (amount == null) return "—";
  return `${amount.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 })} ${currency ?? ""}`.trim();
}
