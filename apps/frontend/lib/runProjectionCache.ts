import type { DeckState } from "./events";
import { currentAuthScope } from "./serviceAuth";

const DATABASE_NAME = "muteki-run-projections";
const DATABASE_VERSION = 2;
const SNAPSHOT_VERSION = 16;
const STORE_NAME = "snapshots";
const META_STORE_NAME = "snapshot_meta";
const MAX_SNAPSHOTS = 6;

export interface RunProjectionSnapshot {
  runId: string;
  seq: number;
  deck: DeckState;
  savedAt: number;
  version: number;
  scope: string;
}

interface RunProjectionMeta {
  runId: string;
  seq: number;
  savedAt: number;
  version: number;
  scope: string;
}

let databasePromise: Promise<IDBDatabase | null> | null = null;
let reconciledOrphans = false;

function openDatabase(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") return Promise.resolve(null);
  if (databasePromise) return databasePromise;
  databasePromise = new Promise((resolve) => {
    const request = indexedDB.open(DATABASE_NAME, DATABASE_VERSION);
    request.onupgradeneeded = () => {
      const database = request.result;
      if (!database.objectStoreNames.contains(STORE_NAME)) {
        database.createObjectStore(STORE_NAME, { keyPath: "runId" });
      }
      if (!database.objectStoreNames.contains(META_STORE_NAME)) {
        database.createObjectStore(META_STORE_NAME, { keyPath: "runId" });
      }
    };
    request.onsuccess = () => {
      const database = request.result;
      database.onversionchange = () => {
        database.close();
        databasePromise = null;
        reconciledOrphans = false;
      };
      resolve(database);
    };
    request.onerror = () => resolve(null);
    request.onblocked = () => resolve(null);
  });
  return databasePromise;
}

function requestValue<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

function transactionDone(transaction: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () => reject(transaction.error);
    transaction.onabort = () => reject(transaction.error);
  });
}

function validSnapshot(value: unknown, runId: string): value is RunProjectionSnapshot {
  if (!value || typeof value !== "object") return false;
  const snapshot = value as Partial<RunProjectionSnapshot>;
  return snapshot.version === SNAPSHOT_VERSION
    && snapshot.scope === currentAuthScope()
    && snapshot.runId === runId
    && Number.isSafeInteger(snapshot.seq)
    && Number(snapshot.seq) > 0
    && !!snapshot.deck
    && snapshot.deck.runId === runId
    && Array.isArray(snapshot.deck.flagConfirmations)
    && Array.isArray(snapshot.deck.hitlHistory)
    && !!snapshot.deck.workerPrompts;
}

export async function loadRunProjection(runId: string): Promise<RunProjectionSnapshot | null> {
  const database = await openDatabase();
  if (!database) return null;
  try {
    const transaction = database.transaction(STORE_NAME, "readonly");
    const done = transactionDone(transaction);
    const value = await requestValue(transaction.objectStore(STORE_NAME).get(runId));
    await done;
    if (validSnapshot(value, runId)) return value;
    if (value) void deleteRunProjection(runId);
  } catch {}
  return null;
}

function validMeta(value: unknown, runId: string, scope: string): value is RunProjectionMeta {
  if (!value || typeof value !== "object") return false;
  const meta = value as Partial<RunProjectionMeta>;
  return meta.version === SNAPSHOT_VERSION
    && meta.scope === scope
    && meta.runId === runId
    && Number.isSafeInteger(meta.seq)
    && Number(meta.seq) > 0;
}

export async function saveRunProjection(runId: string, seq: number, deck: DeckState): Promise<void> {
  if (!runId || !Number.isSafeInteger(seq) || seq <= 0 || deck.runId !== runId) return;
  const database = await openDatabase();
  if (!database) return;
  const scope = currentAuthScope();
  try {
    const hasMetaStore = database.objectStoreNames.contains(META_STORE_NAME);
    const storeNames = hasMetaStore ? [STORE_NAME, META_STORE_NAME] : [STORE_NAME];
    const transaction = database.transaction(storeNames, "readwrite");
    const done = transactionDone(transaction);
    const store = transaction.objectStore(STORE_NAME);
    const metaStore = hasMetaStore ? transaction.objectStore(META_STORE_NAME) : null;
    if (metaStore) {
      const existingMeta = await requestValue(metaStore.get(runId));
      if (validMeta(existingMeta, runId, scope) && existingMeta.seq >= seq) {
        await done;
        return;
      }
    }
    const savedAt = Date.now();
    store.put({
      runId,
      seq,
      deck,
      savedAt,
      version: SNAPSHOT_VERSION,
      scope,
    } satisfies RunProjectionSnapshot);
    if (metaStore) {
      metaStore.put({
        runId,
        seq,
        savedAt,
        version: SNAPSHOT_VERSION,
        scope,
      } satisfies RunProjectionMeta);
      const metas = await requestValue(metaStore.getAll()) as RunProjectionMeta[];
      const current = metas
        .filter((row) => row.version === SNAPSHOT_VERSION)
        .sort((left, right) => right.savedAt - left.savedAt);
      const keepIds = new Set(current.slice(0, MAX_SNAPSHOTS).map((row) => row.runId));
      for (const row of metas) {
        if (row.version !== SNAPSHOT_VERSION || !keepIds.has(row.runId)) {
          store.delete(row.runId);
          metaStore.delete(row.runId);
        }
      }
      if (!reconciledOrphans) {
        reconciledOrphans = true;
        const keys = await requestValue(store.getAllKeys());
        if (keys.length > MAX_SNAPSHOTS) {
          let extra = keys.length - MAX_SNAPSHOTS;
          for (const key of keys) {
            if (extra <= 0) break;
            const id = String(key);
            if (!keepIds.has(id)) {
              store.delete(key);
              extra -= 1;
            }
          }
        }
      }
    } else {
      const keys = await requestValue(store.getAllKeys());
      if (keys.length > MAX_SNAPSHOTS) {
        let extra = keys.length - MAX_SNAPSHOTS;
        for (const key of keys) {
          if (extra <= 0) break;
          if (String(key) !== runId) {
            store.delete(key);
            extra -= 1;
          }
        }
      }
    }
    await done;
  } catch {}
}

export async function deleteRunProjection(runId: string): Promise<void> {
  const database = await openDatabase();
  if (!database) return;
  try {
    const hasMetaStore = database.objectStoreNames.contains(META_STORE_NAME);
    const storeNames = hasMetaStore ? [STORE_NAME, META_STORE_NAME] : [STORE_NAME];
    const transaction = database.transaction(storeNames, "readwrite");
    const done = transactionDone(transaction);
    transaction.objectStore(STORE_NAME).delete(runId);
    if (hasMetaStore) transaction.objectStore(META_STORE_NAME).delete(runId);
    await done;
  } catch {}
}
