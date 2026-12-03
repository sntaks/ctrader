import { commands, events, type EngineSnapshot, type MatchRecord } from "./bindings";
import { errorMessage } from "./connections.svelte";

const idle: EngineSnapshot = {
  running: false,
  phase: "idle",
  stopReason: null,
  pattern: null,
  log: "",
  progress: 0,
  stats: { matches: 0, trades: 0, wins: 0, losses: 0, profit: 0 },
  notice: null,
};

export const engine = $state<{ snapshot: EngineSnapshot; matches: MatchRecord[] }>({
  snapshot: idle,
  matches: [],
});

export async function watchEngine() {
  await events.engineChanged.listen(({ payload }) => {
    engine.snapshot = payload;
  });
  await events.matchChanged.listen(({ payload }) => {
    const index = engine.matches.findIndex((m) => m.matchId === payload.matchId);
    if (index === -1) engine.matches.unshift(payload);
    else engine.matches[index] = payload;
  });

  engine.snapshot = (await commands.engineState()) ?? idle;
  try {
    engine.matches = await commands.matchHistory();
  } catch (e) {
    engine.snapshot = { ...engine.snapshot, notice: `Trade history could not be loaded: ${errorMessage(e)}` };
  }
}

export const phaseLabel: Record<EngineSnapshot["phase"], string> = {
  idle: "Not running",
  armed: "Watching the master",
  buySent: "Buying the copy",
  buyUnknown: "Checking an unconfirmed buy",
  open: "Follower trade open",
  stopped: "Stopped",
};

/** A follower trade is in flight: stopping or closing has to wait for it. */
export function tradeInFlight(snapshot: EngineSnapshot) {
  return snapshot.phase === "open" || snapshot.phase === "buySent" || snapshot.phase === "buyUnknown";
}
