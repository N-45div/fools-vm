// Draws sheets of foolscap: a sheet is a world, a dot is a task. Everything here is a function of what
// it is given: no clock, no chance. A world is 720 x 1000 units, whatever size it is drawn at.
(() => {
  const INK = "#18232C", RED = "#C8281E", BLUE = "#1D4FD8", PAPER = "#F3E2A0", RULE = "#A9BFC4", MARGIN = "#C9524A";
  const AGENTS = [[130, 216], [360, 216], [590, 216]], R = 98;
  const BAND = { x: 40, y: 350, w: 640, h: 74 };
  const GRID = { x: 40, y: 508, step: 16, rows: 18, across: 40 };
  const lerp = (a, b, u) => a + (b - a) * u;
  const clamp = (u) => Math.max(0, Math.min(1, u));

  const inMemory = (task, agent) => {
    const at = (task * 617) % 1000, far = R * Math.sqrt((at + 0.5) / 1000), turn = at * 2.399963;
    return [AGENTS[agent - 1][0] + far * Math.cos(turn), AGENTS[agent - 1][1] + far * Math.sin(turn)];
  };
  const inGrid = (task) => [GRID.x + ((task - 1) % GRID.across + 0.5) * GRID.step, GRID.y + (Math.floor((task - 1) / GRID.across) + 0.5) * GRID.rows];
  const onVolume = (task) => [BAND.x + 20 + (task * 379) % (BAND.w - 40), BAND.y + 14 + (task * 13) % 46];
  const place = (task, code) => {
    const agent = Number(code[1]);
    if (code[0] === "d") return inGrid(task);
    if (code[0] === "m") return inMemory(task, agent);
    const [x, y] = onVolume(task);
    return code[0] === "v" ? [x, y] : [AGENTS[agent - 1][0], BAND.y - 14];
  };

  // The lines of a world, by task: [index, from, to] in the log's order.
  const byTask = (flat, tasks) => {
    const lines = Array.from({ length: tasks + 1 }, () => []);
    for (let at = 0; at < flat.length; at += 5) lines[flat[at + 1]].push([at / 5, flat[at + 3], flat[at + 4]]);
    return lines;
  };
  const dealt = (task) => ((task - 1) % 3) + 1;

  // Where a task is after `p` lines of the log, when a line takes `flight` lines to cross.
  const where = (task, lines, p, flight) => {
    let last = -1;
    for (let low = 0, high = lines.length; low < high; ) {
      const mid = (low + high) >> 1;
      if (lines[mid][0] < p) { last = mid; low = mid + 1; } else high = mid;
    }
    if (last < 0) return { at: inMemory(task, dealt(task)), done: false };
    const [index, from, to] = lines[last];
    const target = to === 0 ? inGrid(task) : inMemory(task, to);
    const next = last + 1 < lines.length ? lines[last + 1][0] - index : Infinity;
    const u = clamp((p - index) / Math.min(flight, next));
    if (u >= 1) return { at: target, done: to === 0 };
    const start = inMemory(task, from), middle = [(start[0] + target[0]) / 2, to === 0 ? 420 : 575];
    const v = 1 - u;
    return { at: [0, 1].map((k) => v * v * start[k] + 2 * u * v * middle[k] + u * u * target[k]), done: false, flying: true };
  };

  const paper = (c, name, note) => {
    c.fillStyle = "rgba(6,18,15,.35)";
    c.fillRect(10, 12, 720, 1000);
    c.fillStyle = PAPER;
    c.fillRect(0, 0, 720, 1000);
    c.strokeStyle = RULE;
    c.lineWidth = 1.2;
    c.beginPath();
    for (let y = 75; y < 1000; y += 25) { c.moveTo(0, y); c.lineTo(720, y); }
    c.stroke();
    c.strokeStyle = MARGIN;
    c.lineWidth = 1.6;
    c.beginPath(); c.moveTo(24, 0); c.lineTo(24, 1000); c.stroke();
    c.fillStyle = INK;
    c.textAlign = "left";
    c.font = '38px "Archivo Black"';
    c.fillText(name, 40, 52);
    if (note) { c.font = '600 24px "IBM Plex Mono"'; c.textAlign = "right"; c.fillText(note, 690, 50); }
  };
  const furniture = (c) => {
    c.strokeStyle = INK;
    c.lineWidth = 2;
    for (const [x, y] of AGENTS) { c.beginPath(); c.arc(x, y, R + 8, 0, 7); c.stroke(); }
    c.fillStyle = "rgba(24,35,44,.12)";
    c.fillRect(BAND.x, BAND.y, BAND.w, BAND.h);
    c.fillStyle = "rgba(24,35,44,.16)";
    for (let task = 1; task <= 1000; task++) { const [x, y] = inGrid(task); c.fillRect(x - 1.2, y - 1.2, 2.4, 2.4); }
  };
  // Over the dots, on paper of their own.
  const words = (c, labels, count) => {
    c.font = '600 23px "IBM Plex Mono"';
    c.lineJoin = "round";
    const write = (text, x, y, align) => {
      c.textAlign = align;
      c.strokeStyle = PAPER; c.lineWidth = 9; c.strokeText(text, x, y);
      c.fillStyle = INK; c.fillText(text, x, y);
    };
    AGENTS.forEach(([x], at) => write(labels?.[at] ?? `agent ${at + 1}`, x, 95, "center"));
    write("/fools, the shared volume", BAND.x, BAND.y + BAND.h + 25, "left");
    write("done", GRID.x, GRID.y - 8, "left");
    write(count, GRID.x + 640, GRID.y - 8, "right");
  };
  const dot = (c, [x, y], r, colour) => { c.fillStyle = colour; c.beginPath(); c.arc(x, y, r, 0, 7); c.fill(); };
  const hole = (c, [x, y], r = 6) => {
    c.strokeStyle = RED;
    c.lineWidth = 2.6;
    c.beginPath(); c.arc(x, y, r, 0, 7); c.stroke();
  };
  const number = (n) => n.toLocaleString("en-US");

  // A sheet at x, y, as wide as w. `draw` is given the context in the sheet's units.
  const sheet = (c, { x, y, w, turn = 0 }, draw) => {
    c.save();
    c.translate(x, y);
    c.scale(w / 720, w / 720);
    c.rotate(turn);
    draw();
    c.restore();
  };
  // A team's sheet after `p` lines; `still` from 0 to 1 draws each task towards where it was at the cut.
  const team = (c, { name, note, lines, tasks, p, flight, still = 0, places, labels }) => {
    paper(c, name, note);
    const dots = [];
    let done = 0;
    for (let task = 1; task <= tasks; task++) {
      const now = where(task, lines[task], p, flight);
      let { at } = now, landed = now.done;
      if (still > 0) {
        const code = places[task - 1].split(" ")[0], there = place(task, code);
        at = [lerp(at[0], there[0], still), lerp(at[1], there[1], still)];
        landed = code[0] === "d";
      }
      done += landed;
      dots.push([at, landed ? 6 : now.flying ? 4.6 : 3.5]);
    }
    furniture(c);
    for (const [at, r] of dots) dot(c, at, r, INK);
    words(c, labels, `${number(done)} of ${number(tasks)}`);
    return done;
  };

  window.Sheet = { INK, RED, BLUE, PAPER, AGENTS, R, BAND, GRID, lerp, clamp, byTask, where, place, inGrid, inMemory, onVolume, dealt, paper, furniture, words, dot, hole, sheet, team, number };
})();
