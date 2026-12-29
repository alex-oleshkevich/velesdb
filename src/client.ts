
export type Name = keyof Tables & string;
export type Row<T extends Name> = Tables[T]["row"];
export interface Page<R> { data: R[]; next: string | null; prev: string | null; count?: number; count_exact?: boolean }
export interface Query {
  filter?: string; search?: string; sort?: string; select?: string; limit?: number;
  after?: string; before?: string; page?: number; offset?: number; count?: "none" | "about" | "exact";
}
export interface Change<R> { action: "insert" | "update" | "delete"; table: string; id: string; row?: R }
export interface User { id: string; email: string | null; name: string | null; role: string; [key: string]: Json }
export type Entered = { token: string; user: User } | { mfa: string; methods: string[] };

export class VelesError extends Error {
  constructor(public status: number, public code: string, message: string, public fields: Record<string, string> = {}) {
    super(message);
  }
}

/** Puts values into a filter safely: filter`status == ${s} && price > ${n}` */
export function filter(parts: TemplateStringsArray, ...values: (string | number | boolean | null | Date)[]): string {
  return parts.reduce((out, p, i) => out + p + (i < values.length ? literal(values[i]!) : ""), "");
}
function literal(v: string | number | boolean | null | Date): string {
  if (v instanceof Date) return JSON.stringify(v.toISOString());
  if (typeof v !== "string") return String(v);
  return `"${v.replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\n/g, "\\n").replace(/\t/g, "\\t")}"`;
}

export function createClient(url: string, options: { token?: string; fetch?: typeof fetch } = {}) {
  const base = url.replace(/\/$/, "");
  const call = options.fetch ?? fetch;
  let token = options.token;

  async function send(method: string, path: string, body?: unknown, headers: Record<string, string> = {}): Promise<any> {
    const form = body instanceof FormData;
    const res = await call(base + path, {
      method,
      credentials: "include",
      headers: {
        ...(token ? { authorization: `Bearer ${token}` } : {}),
        ...(body !== undefined && !form ? { "content-type": "application/json" } : {}),
        ...headers,
      },
      body: body === undefined ? undefined : form ? (body as FormData) : JSON.stringify(body),
    });
    const text = await res.text();
    const data = text ? JSON.parse(text) : null;
    if (!res.ok) throw new VelesError(res.status, data?.error?.code ?? "error", data?.error?.message ?? res.statusText, data?.error?.fields);
    return data;
  }
  const query = (q: object = {}) => {
    const p = new URLSearchParams();
    for (const [k, v] of Object.entries(q)) if (v !== undefined && v !== null) p.set(k, String(v));
    const s = p.toString();
    return s ? `?${s}` : "";
  };
  const entered = (e: Entered) => {
    if ("token" in e) token = e.token;
    return e;
  };

  return {
    setToken(t: string | undefined) { token = t; },
    from<T extends Name>(table: T) {
      const at = `/api/${table}`;
      const one = (id: string) => `${at}/${encodeURIComponent(id)}`;
      return {
        list: (q?: Query): Promise<Page<Row<T>>> => send("GET", at + query(q)),
        async *each(q: Query = {}): AsyncGenerator<Row<T>> {
          let after = q.after;
          do {
            const page: Page<Row<T>> = await send("GET", at + query({ ...q, after }));
            yield* page.data;
            after = page.next ?? undefined;
          } while (after);
        },
        get: (id: string, select?: string): Promise<Row<T>> => send("GET", one(id) + query({ select })),
        create: (row: Tables[T]["create"]): Promise<Row<T>> => send("POST", at, row),
        createMany: (rows: Tables[T]["create"][]): Promise<{ data: Row<T>[] }> => send("POST", at, rows),
        update: (id: string, row: Tables[T]["update"], ifUpdatedAt?: string): Promise<Row<T>> =>
          send("PATCH", one(id), row, ifUpdatedAt ? { "if-match": `"${ifUpdatedAt}"` } : {}),
        upsert: (id: string, row: Tables[T]["create"], ifUpdatedAt?: string): Promise<Row<T>> =>
          send("PUT", one(id), row, ifUpdatedAt ? { "if-match": `"${ifUpdatedAt}"` } : {}),
        delete: (id: string, ifUpdatedAt?: string): Promise<null> =>
          send("DELETE", one(id), undefined, ifUpdatedAt ? { "if-match": `"${ifUpdatedAt}"` } : {}),
        group: (q: { by?: string; show?: string; filter?: string }): Promise<{ data: Record<string, Json>[] }> =>
          send("GET", `${at}/group` + query(q)),
        /** Calls back on every change the person may see. Gives a function that stops it. */
        listen: (q: { id?: string; filter?: string }, on: (c: Change<Row<T>>) => void) =>
          stream(`/events${query({ sub: JSON.stringify([{ table, ...q }]) })}`, (name, data) => name === "change" && on(data)),
      };
    },
    batch: (steps: { do: "create" | "update" | "upsert" | "delete"; table: Name; id?: string; row?: object }[]): Promise<{ data: Json[] }> =>
      send("POST", "/api/batch", steps),
    channel: (name: string) => ({
      say: (body: Json) => send("POST", `/channels/${encodeURIComponent(name)}`, body),
      listen: (on: (m: { from: string | null; body: any }) => void) =>
        stream(`/events${query({ channels: name })}`, (event, data) => event === "channel" && on(data)),
    }),
    files: {
      upload: (file: File | Blob, name = "file"): Promise<{ data: { id: string; name: string; mime: string; size: number }[] }> => {
        const form = new FormData();
        form.append("file", file, file instanceof File ? file.name : name);
        return send("POST", "/files", form);
      },
      link: (id: string, minutes: number): Promise<{ url: string }> => send("POST", `/files/${id}/link`, { minutes }),
      url: (id: string) => `${base}/files/${id}`,
    },
    auth: {
      signUp: (fields: { email: string; password: string; [key: string]: Json }) => send("POST", "/auth/sign-up", fields).then(entered),
      signIn: (email: string, password: string): Promise<Entered> => send("POST", "/auth/sign-in", { email, password }).then(entered),
      mfa: (mfa: string, code: string): Promise<Entered> => send("POST", "/auth/mfa", { mfa, code }).then(entered),
      askLink: (email: string) => send("POST", "/auth/link", { email }),
      useLink: (p: { token: string } | { email: string; code: string }): Promise<Entered> => send("POST", "/auth/link/confirm", p).then(entered),
      signOut: (everywhere = false) => send("POST", "/auth/sign-out", { everywhere }).then(() => { token = undefined; }),
      me: (): Promise<{ user: User; mfa: boolean; sudo: boolean }> => send("GET", "/auth/me"),
      sudo: (p: { password?: string; code?: string }) => send("POST", "/auth/sudo", p),
    },
    call: (name: string, body: Json): Promise<any> => send("POST", `/fn/${name}`, body),
  };

  function stream(path: string, on: (event: string, data: any) => void): () => void {
    const stop = new AbortController();
    let last = "";
    (async () => {
      let wait = 500;
      while (!stop.signal.aborted) {
        try {
          const res = await call(base + path, {
            credentials: "include",
            signal: stop.signal,
            headers: { ...(token ? { authorization: `Bearer ${token}` } : {}), ...(last ? { "last-event-id": last } : {}) },
          });
          if (res.status >= 400 && res.status < 500) return on("refused", { status: res.status });
          if (!res.ok || !res.body) throw new Error(res.statusText);
          wait = 500;
          const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
          let rest = "";
          for (;;) {
            const { value, done } = await reader.read();
            if (done) break;
            rest += value;
            const blocks = rest.split("\n\n");
            rest = blocks.pop() ?? "";
            for (const b of blocks) {
              const get = (k: string) => b.split("\n").filter((l) => l.startsWith(`${k}:`)).map((l) => l.slice(k.length + 1).trimStart()).join("\n");
              if (get("id")) last = get("id");
              if (get("event")) on(get("event"), JSON.parse(get("data") || "null"));
            }
          }
        } catch {
          if (stop.signal.aborted) return;
        }
        await new Promise((r) => setTimeout(r, wait));
        wait = Math.min(wait * 2, 30_000);
      }
    })();
    return () => stop.abort();
  }
}
