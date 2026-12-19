import { useId, useState, type FormEvent, type ReactNode } from "react";
import { Code, sentence } from "./text";
import type { Choices, Detection, Unresolved } from "./types";

/** Which part of the setup is being changed. */
export type Part = "database" | "routing" | "migrations";

/** The part of the sheet a missing setting belongs to. */
export const partOf = (key: string): Part =>
  key.startsWith("database.") ? "database" : key.startsWith("migrations.") ? "migrations" : "routing";

/** The choices each part owns, so "Use what was found" can clear just those. */
const OWNED: Record<Part, (keyof Choices)[]> = {
  database: ["db_service", "db_user"],
  routing: ["routing_file", "routing_variable", "restart", "app_database"],
  migrations: ["migrations_dirs", "migrations_command"],
};

export const hasChoice = (choices: Choices, part: Part) => OWNED[part].some((k) => choices[k] !== null);

export const anyChoice = (choices: Choices) => Object.values(choices).some((v) => v !== null);

export const cleared = (choices: Choices, part: Part): Choices => {
  const next = { ...choices };
  for (const k of OWNED[part]) (next[k] as null) = null;
  return next;
};

const list = (text: string) => text.split(",").map((v) => v.trim()).filter(Boolean);

/**
 * One fact on the Add project sheet: what was found, a "Change" control, and
 * the field that opens in place. A setting detection couldn't find shows as a
 * Query here, where it's filled in.
 */
export function Fact({ title, missing, editing, canEdit, chosen, onEdit, onReset, editor, children }: {
  title: string;
  missing: Unresolved[];
  editing: boolean;
  /** False for a project that already has a sidetrack.toml, and while busy. */
  canEdit: boolean;
  /** The user changed something here. */
  chosen: boolean;
  onEdit: () => void;
  onReset: () => void;
  editor: ReactNode;
  children: ReactNode;
}) {
  return (
    <div className={`fact${missing.length ? " fact-missing" : ""}${editing ? " fact-editing" : ""}`}>
      <div className="fact-head">
        <h3>{title}</h3>
        {canEdit && !editing && (
          <span className="fact-tools">
            {chosen && <button type="button" className="text-button" onClick={onReset}>Use what was found</button>}
            <button type="button" className="text-button" onClick={onEdit} aria-label={`Change ${title.toLowerCase()}`}>Change</button>
          </span>
        )}
      </div>
      {children}
      {missing.map((u) => (
        <p key={u.key} className="query"><strong>Query</strong> <Code text={sentence(u.message)} /></p>
      ))}
      {editing && editor}
    </div>
  );
}

function Buttons({ onCancel }: { onCancel: () => void }) {
  return (
    <div className="field-row">
      <button type="submit" className="secondary">Check again</button>
      <button type="button" className="text-button" onClick={onCancel}>Cancel</button>
    </div>
  );
}

export function DatabaseField({ d, onApply, onCancel }: {
  d: Detection;
  onApply: (c: Partial<Choices>) => void;
  onCancel: () => void;
}) {
  const id = useId();
  const likely = d.candidates.db_services;
  const others = d.candidates.services.filter((s) => !likely.some((c) => c.value === s));
  const [service, setService] = useState(d.db_service || likely[0]?.value || others[0] || "");
  const [user, setUser] = useState(d.user ?? "postgres");
  const submit = (e: FormEvent) => {
    e.preventDefault();
    onApply({ db_service: service || null, db_user: user.trim() && user.trim() !== (d.user ?? "postgres") ? user.trim() : d.choices.db_user });
  };
  return (
    <form className="inline-field add-field" onSubmit={submit}>
      <label htmlFor={`${id}-svc`}>Compose service that runs Postgres</label>
      <select id={`${id}-svc`} value={service} onChange={(e) => setService(e.target.value)} autoFocus>
        {likely.map((c) => <option key={c.value} value={c.value}>{c.value} ({c.evidence})</option>)}
        {others.map((s) => <option key={s} value={s}>{s}</option>)}
      </select>
      <label htmlFor={`${id}-user`}>Database user (needs CREATEDB)</label>
      <input id={`${id}-user`} className="db" value={user} onChange={(e) => setUser(e.target.value)} spellCheck={false} autoComplete="off" />
      <Buttons onCancel={onCancel} />
    </form>
  );
}

const OTHER = "__other__";

export function RoutingField({ d, proxy, restart, onApply, onCancel }: {
  d: Detection;
  proxy: boolean;
  /** The services recreated after a switch, as shown now. */
  restart: string[];
  onApply: (c: Partial<Choices>) => void;
  onCancel: () => void;
}) {
  const id = useId();
  const found = d.candidates.routing;
  const key = (c: { file: string; variable: string }) => JSON.stringify([c.file, c.variable]);
  const current = d.routing ? key(d.routing) : found.find((c) => !c.tracked) ? key(found.find((c) => !c.tracked)!) : OTHER;
  const [pick, setPick] = useState(current);
  const [file, setFile] = useState(d.routing?.file ?? ".env");
  const [variable, setVariable] = useState(d.routing?.variable ?? "DATABASE_URL");
  const [database, setDatabase] = useState(d.active_db);
  const services = d.candidates.services.filter((s) => s !== d.db_service);
  const [recreate, setRecreate] = useState<string[]>(restart);
  // Proxy mode needs no env file, only the name the app connects with.
  const none = proxy && pick === "";
  const submit = (e: FormEvent) => {
    e.preventDefault();
    const chosen = found.find((c) => key(c) === pick);
    onApply({
      routing_file: none ? null : chosen?.file ?? file.trim(),
      routing_variable: none ? null : chosen?.variable ?? variable.trim(),
      app_database: none ? database.trim() || null : null,
      restart: recreate,
    });
  };
  return (
    <form className="inline-field add-field" onSubmit={submit}>
      <label htmlFor={`${id}-var`}>{proxy ? "Where the app's database name is" : "Variable that holds the database name"}</label>
      <select id={`${id}-var`} value={pick} onChange={(e) => setPick(e.target.value)} autoFocus>
        {found.map((c) => (
          <option key={key(c)} value={key(c)} disabled={c.tracked}>
            {c.variable} in {c.file} (holds {c.database}{c.tracked ? "; tracked by git" : ""})
          </option>
        ))}
        <option value={OTHER}>Another env file and variable</option>
        {proxy && <option value="">Not in an env file</option>}
      </select>
      {pick === OTHER && (
        <>
          <label htmlFor={`${id}-file`}>Env file, from the repo's top folder (must not be tracked by git)</label>
          <input id={`${id}-file`} className="db" value={file} onChange={(e) => setFile(e.target.value)} spellCheck={false} autoComplete="off" required />
          <label htmlFor={`${id}-name`}>Variable in it</label>
          <input id={`${id}-name`} className="db" value={variable} onChange={(e) => setVariable(e.target.value)} spellCheck={false} autoComplete="off" required />
        </>
      )}
      {none && (
        <>
          <label htmlFor={`${id}-db`}>Database name the app connects to</label>
          <input id={`${id}-db`} className="db" value={database} onChange={(e) => setDatabase(e.target.value)} list={`${id}-dbs`} spellCheck={false} autoComplete="off" required />
          <datalist id={`${id}-dbs`}>{d.candidates.app_databases.map((c) => <option key={c.value} value={c.value} />)}</datalist>
        </>
      )}
      {services.length > 0 && (
        <fieldset className="add-checks">
          <legend>{proxy ? "App services to stop while their database is copied" : "App services to recreate after a switch"}</legend>
          {services.map((s) => (
            <label key={s} className="confirm key">
              <input type="checkbox" checked={recreate.includes(s)} onChange={(e) => setRecreate((r) => e.target.checked ? [...r, s] : r.filter((x) => x !== s))} />
              <span className="db">{s}</span>
            </label>
          ))}
        </fieldset>
      )}
      <Buttons onCancel={onCancel} />
    </form>
  );
}

export function MigrationsField({ d, onApply, onCancel }: {
  d: Detection;
  onApply: (c: Partial<Choices>) => void;
  onCancel: () => void;
}) {
  const id = useId();
  const found = d.candidates.migrations;
  const [dirs, setDirs] = useState(d.migrations.dirs.join(", "));
  const [command, setCommand] = useState(d.migrations.command ?? "");
  const submit = (e: FormEvent) => {
    e.preventDefault();
    onApply({ migrations_dirs: list(dirs), migrations_command: command.trim() });
  };
  return (
    <form className="inline-field add-field" onSubmit={submit}>
      {found.length > 1 && (
        <>
          <label htmlFor={`${id}-found`}>Migrations found</label>
          <select id={`${id}-found`} defaultValue="" onChange={(e) => {
            const m = found[Number(e.target.value)];
            if (m) { setDirs(m.dirs.join(", ")); setCommand(m.command ?? ""); }
          }}>
            <option value="" disabled>Fill in from one of them</option>
            {found.map((m, i) => <option key={`${m.tool}:${m.dirs.join()}`} value={i}>{m.tool} in {m.dirs.join(", ")}</option>)}
          </select>
        </>
      )}
      <label htmlFor={`${id}-dirs`}>Folders with one file or folder per migration, comma-separated</label>
      <input id={`${id}-dirs`} className="db" value={dirs} onChange={(e) => setDirs(e.target.value)} spellCheck={false} autoComplete="off" autoFocus />
      <label htmlFor={`${id}-cmd`}>Command that migrates the database the app uses</label>
      <input id={`${id}-cmd`} className="db" value={command} onChange={(e) => setCommand(e.target.value)} spellCheck={false} autoComplete="off" />
      <Buttons onCancel={onCancel} />
    </form>
  );
}
