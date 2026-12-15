// The connection to crc on the computer: one WebSocket, the token first,
// then small JSON messages either way. Everything the page shows is state
// kept here.

export type Session = {
  id: string;
  title: string;
  workspace: string;
  folder: string;
  agent: boolean;
  permission?: boolean;
};

export type Item =
  | { by: 'person' | 'agent'; text: string }
  | { tool: string; what: string };

export type Workspace = { key: string; name: string };

// What a new session runs: a plain terminal, or Claude Code.
export type Kind = 'shell' | 'agent';

export type Status = 'unpaired' | 'refused' | 'connecting' | 'connected' | 'reconnecting';

type Run = { id: string; place: string; title: string; status: string };
type RunDetail = {
  id: string;
  status: string;
  steps: { name: string; status: string }[];
  diff: string;
  cut: boolean;
};

type Incoming = {
  flows?: boolean;
  runs?: Run[];
  run?: RunDetail;
  runError?: boolean;
  ready?: boolean;
  ticket?: string;
  id?: string;
  accepted?: boolean;
  sessions?: Session[];
  screen?: { id: string; text: string };
  chat?: { id: string; anew: boolean; sure: boolean; items: Item[] };
  gone?: string;
  workspaces?: Workspace[];
  started?: { id: string };
  refused?: string;
};

const TOKEN = 'token';
const LIST_EVERY = 5000;

class Link {
  status = $state<Status>('connecting');
  sessions = $state<Session[]>([]);
  listed = $state(false);
  flows = $state(false);
  runs = $state<Run[]>([]);
  detail = $state<RunDetail | null>(null);
  loadingRun = $state(false);
  runError = $state(false);

  readRuns(id?: string) {
    if (!this.flows || this.loadingRun || this.status !== 'connected') return;
    this.loadingRun = true;
    this.runError = false;
    this.detail = null;
    this.#send({ op: 'runs', id });
  }
  open = $state<Session | null>(null);
  screen = $state('');
  items = $state<Item[]>([]);
  // False when the conversation was matched by folder, not by the agent's
  // own note of which one this terminal is in.
  sure = $state(true);
  // Where a new session can be started: the workspaces of crc on the
  // computer, by name. `null` until crc has said.
  workspaces = $state<Workspace[] | null>(null);
  // The workspace a session is being started in and its kind, until crc
  // answers.
  starting = $state<{ key: string; kind: Kind } | null>(null);
  // Why the last start was refused.
  refused = $state('');
  // Counts every message that changed what is shown, for scrolling.
  beat = $state(0);

  // In memory only. Never replay a command after an uncertain send.
  drafts = $state<Record<string, string>>({});
  warnings = $state<Record<string, string>>({});
  pending = $state<Record<string, string>>({});
  #next = 0;
  #waiting = new Map<string, { id: string; submit: boolean; timer: number }>();

  #settle(ticket: string, id: string, accepted: boolean) {
    const request = this.#waiting.get(ticket);
    if (!request || request.id !== id) return;
    clearTimeout(request.timer);
    this.#waiting.delete(ticket);
    delete this.pending[id];
    if (!accepted) {
      this.warnings[id] = 'Delivery uncertain. Check Screen before retrying.';
    } else if (request.submit) {
      delete this.drafts[id];
    }
  }

  #socket: WebSocket | null = null;
  #retry = 1000;
  // The session just started, opened as soon as crc lists it.
  #wanted: string | null = null;
  #timers: number[] = [];

  start() {
    // A token given in the address comes after the '#', which a browser
    // never sends anywhere. It is kept on this device and taken out of
    // the address.
    if (location.hash.length > 1) {
      localStorage.setItem(TOKEN, location.hash.slice(1));
      history.replaceState(null, '', location.pathname);
    }
    document.addEventListener('visibilitychange', () => {
      if (!document.hidden && (!this.#socket || this.#socket.readyState > 1)) this.connect();
    });
    this.connect();
  }

  pair(token: string) {
    const given = token.trim();
    if (!given) return;
    localStorage.setItem(TOKEN, given);
    this.connect();
  }

  connect() {
    if (this.#socket && this.#socket.readyState < 2) return;
    const token = localStorage.getItem(TOKEN);
    if (!token) {
      if (this.status !== 'refused') this.status = 'unpaired';
      return;
    }
    this.status = this.status === 'reconnecting' ? 'reconnecting' : 'connecting';
    const scheme = location.protocol === 'https:' ? 'wss://' : 'ws://';
    const ours = new WebSocket(scheme + location.host + '/ws');
    this.#socket = ours;
    let ready = false;
    let opened = false;
    ours.onopen = () => {
      opened = true;
      ours.send(JSON.stringify({ token }));
    };
    ours.onmessage = (event) => {
      if (this.#socket !== ours) return;
      const message = JSON.parse(String(event.data)) as Incoming;
      if (message.ticket && message.id) {
        this.#settle(message.ticket, message.id, message.accepted === true);
      } else if (message.runs || message.run || message.runError) {
        this.loadingRun = false;
        this.runError = Boolean(message.runError);
        if (message.runs) this.runs = message.runs;
        this.detail = message.run ?? null;
      } else if (message.ready) {
        this.flows = Boolean(message.flows);
        ready = true;
        this.#retry = 1000;
        this.status = 'connected';
        this.#timers.push(window.setInterval(() => this.#send({ op: 'ping' }), 30000));
        this.#timers.push(window.setInterval(() => this.#send({ op: 'list' }), LIST_EVERY));
        this.#send({ op: 'list' });
        this.#send({ op: 'workspaces' });
        if (this.open) this.#send({ op: 'open', id: this.open.id });
      } else if (message.sessions) {
        this.sessions = message.sessions;
        this.listed = true;
        // The open session follows the list: a terminal becomes an agent when
        // one is started in it, and its title can change.
        const now = this.open && this.sessions.find((session) => session.id === this.open?.id);
        if (now) this.open = now;
        const wanted = this.sessions.find((session) => session.id === this.#wanted);
        if (wanted) {
          this.#wanted = null;
          this.look(wanted);
        }
      } else if (message.workspaces) {
        this.workspaces = message.workspaces;
      } else if (message.started) {
        this.starting = null;
        this.#wanted = message.started.id;
        this.#send({ op: 'list' });
      } else if (message.refused !== undefined) {
        this.starting = null;
        this.refused = message.refused || 'crc refused';
      } else if (message.screen && message.screen.id === this.open?.id) {
        this.screen = message.screen.text;
        this.beat++;
      } else if (message.chat && message.chat.id === this.open?.id) {
        if (message.chat.anew) {
          this.items = message.chat.items;
          this.sure = message.chat.sure;
        } else {
          this.items.push(...message.chat.items);
        }
        this.beat++;
      } else if (message.gone !== undefined && message.gone === this.open?.id) {
        this.open = null;
        this.#send({ op: 'list' });
      }
    };
    ours.onclose = () => {
      if (this.#socket !== ours) return;
      this.#stop();
      // Closed before it was let in: the token is not the one crc has.
      if (!ready && opened) {
        localStorage.removeItem(TOKEN);
        this.status = 'refused';
        return;
      }
      this.status = 'reconnecting';
      this.starting = null;
      setTimeout(() => { if (this.#socket === ours) this.connect(); }, this.#retry);
      this.#retry = Math.min(this.#retry * 2, 15000);
    };
  }

  look(session: Session) {
    if (this.open?.id === session.id) return;
    if (this.open) this.#send({ op: 'close' });
    this.open = session;
    this.screen = '';
    this.items = [];
    this.sure = true;
    this.#send({ op: 'open', id: session.id });
  }

  leave() {
    if (!this.open) return;
    this.open = null;
    this.#send({ op: 'close' });
    this.#send({ op: 'list' });
  }

  askWorkspaces() {
    this.#send({ op: 'workspaces' });
  }

  // A new terminal or agent in the workspace with this key. The command
  // and the folder are decided by crc on the computer; the page names the
  // workspace and the kind only.
  startIn(workspace: Workspace, kind: Kind) {
    if (this.starting || this.status !== 'connected') return;
    this.refused = '';
    this.starting = { key: workspace.key, kind };
    this.#send({ op: 'new', workspace: workspace.key, kind });
  }

  input(id: string, text: string, enter = false) {
    if (!text || id !== this.open?.id || this.pending[id]) return;
    if (this.status !== 'connected' || this.#socket?.readyState !== 1) {
      this.warnings[id] = 'Disconnected. Input was not sent.';
      return;
    }
    const ticket = String(++this.#next);
    this.pending[id] = ticket;
    delete this.warnings[id];
    const timer = window.setTimeout(() => this.#settle(ticket, id, false), 10000);
    this.#waiting.set(ticket, { id, submit: enter, timer });
    try {
      this.#send({ op: 'input', id, ticket, text, enter });
    } catch {
      this.#settle(ticket, id, false);
    }
  }

  #stop() {
    this.flows = false;
    this.runs = [];
    this.detail = null;
    this.loadingRun = false;
    for (const timer of this.#timers) clearInterval(timer);
    this.#timers = [];
    for (const [ticket, { id }] of this.#waiting) this.#settle(ticket, id, false);
  }

  forget() {
    localStorage.removeItem(TOKEN);
    this.#stop();
    this.drafts = {};
    this.warnings = {};
    this.#socket?.close();
    this.#socket = null;
    this.open = null;
    this.status = 'unpaired';
  }

  #send(message: Record<string, unknown>) {
    if (this.#socket?.readyState === 1) this.#socket.send(JSON.stringify(message));
  }
}

export const link = new Link();

// What a session is called: the workspace as the sidebar on the computer
// has it, else its folder, else what runs there.
export function nameOf(session: Session): string {
  return session.workspace || session.folder || kindOf(session);
}

export function kindOf(session: Session): string {
  return session.agent ? 'Claude Code' : session.title || 'Terminal';
}

// The line under the name. For an agent the title is what it calls the
// conversation, which tells two in one workspace apart.
export function aboutOf(session: Session): string {
  const name = nameOf(session);
  const parts = session.agent ? [session.title, session.folder] : [session.folder];
  return parts.filter((part, at) => part && part !== name && parts.indexOf(part) === at).join(' · ');
}
