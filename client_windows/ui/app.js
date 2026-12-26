import { h, icon, menu, setIcon, tool } from './dom.js';
import { setLook } from './look.js';
import * as panels from './panels.js';
import { OF_SERVICE, pages } from './pages.js';
import * as sound from './player.js';
import { player } from './player.js';
import { checkAccounts, complain, emit, enabled, invoke, listen, markOriginals, on, refreshSaved, serviceOf, SERVICES, setService, signedAs, state } from './store.js';
import { forgetRows } from './tracks.js';
import * as update from './update.js';

const frame = window.__TAURI__.window.getCurrentWindow();
const $ = (id) => document.getElementById(id);
const [page, query, settings, full] = ['page', 'query', 'settings', 'full'].map($);

/* Pages */
const MENU = { home: ['Главная', 'house'], library: ['Моя музыка', 'music-2'], playlists: ['Плейлисты', 'list-music'], charts: ['Чарты', 'chart-column'], downloads: ['Загрузки', 'download'] };
/** The pages inside of a section keep it marked in the menu. */
const SECTION = { recommended: 'home', recent: 'home', playlist: 'playlists', friends: 'library', person: 'library' };
/** What the field at the top does on the pages it filters; elsewhere it searches for music. */
const FILTERED = { library: 'Поиск в моей музыке...', friends: 'Имя или ссылка на страницу' };
let current = {};
let leave = [];
/** Where the user came from and, after a way back, where the way forward leads. */
const [visited, ahead] = [[], []];
/** The page as it is left: with the words in the field and its place. */
const left = () => ({ ...current, typed: current.name === 'search' ? current.params.query : query.value, top: page.scrollTop });

/** `instead`: the page that is open is gone, and no way may lead back to it. */
function go(name, params = {}, instead = false) {
  // Other words in the search or the section that is open already are no step.
  const same = current.name === name && (name === 'search' || MENU[name]);
  if (current.name && !same && !instead) visited.push(left());
  ahead.length = 0;
  if (FILTERED[name]) query.value = '';
  current = { name, params };
  show();
}

function turn(from, to) {
  const next = from.pop();
  if (!next) return;
  to.push(left());
  query.value = next.typed;
  current = next;
  show(next.top, true);
}
const goBack = () => turn(visited, ahead);

/** The side buttons of a mouse. Back first closes what lies over the page; forward waits until nothing does. */
function step(forward) {
  const over = document.querySelector('.pane, dialog, #full:not([hidden]) .pop:not([hidden])');
  if (forward) {
    if (!over && full.hidden) turn(ahead, visited);
  } else if (over) over.close();
  else if (!full.hidden) isMini() ? setMini(false) : openFull(false);
  else if (!settings.hidden) openSettings(false);
  else goBack();
}

function show(top = 0, back = false) {
  leave.forEach((stop) => stop());
  leave = [];
  forgetRows();
  page.replaceChildren();
  const { name, params } = current;
  const mine = current;
  if (name !== 'search' && !FILTERED[name]) query.value = '';
  query.placeholder = query.ariaLabel = FILTERED[name] ?? 'Поиск музыки...';
  $('clear').hidden = !query.value;
  if (name !== 'search' && !MENU[name]) page.append(h('div.head', { style: 'margin:0 0 6px -8px' }, tool('chevron-left', 'Назад', goBack)));
  pages[name]({ page, params, back, go, search: () => query.value, alive: () => current === mine, listen: (names, run) => leave.push(on(names, run)) });
  drawSide();
  // A long table draws its rows in steps, so the place may come into being only some frames later.
  let [tall, still] = [0, 0];
  const reach = () => {
    if (current !== mine) return;
    page.scrollTop = top;
    still = page.scrollHeight > tall ? 0 : still + 1;
    tall = page.scrollHeight;
    if (still < 10 && page.scrollTop < top - 1) requestAnimationFrame(reach);
  };
  reach();
}

on('open', ({ detail: [name, params] }) => {
  openFull(false);
  // The rows of an artist or an album lead to the page they stand on.
  if (params.id && current.name === name && current.params.id === params.id) return;
  go(name, params);
  if (name === 'search') {
    query.value = params.query;
    $('clear').hidden = false;
  }
});
// The base of originals has come or was switched off, and these pages have what Yandex has removed.
on('marks', () => ['search', 'artist', 'album'].includes(current.name) && show(page.scrollTop));

/** The button beside «О приложении» shows the scheme it turns on. */
const scheme = tool('sun', '', () => setLook({ theme: state.look.theme === 'dark' ? 'light' : 'dark' }), 'button.scheme');
on('look', () => (state.look.theme === 'dark' ? setIcon(scheme, 'sun', 'Светлая тема') : setIcon(scheme, 'moon', 'Тёмная тема')));

/* The side menu is made once and then only marked: made anew, the button under the pointer would blink. */
const entry = (title, picture, onclick) => h('button', { type: 'button', title, onclick }, icon(picture), title);
const sections = Object.entries(MENU).map(([name, [title, picture]]) => [name, entry(title, picture, () => go(name))]);
const services = Object.keys(SERVICES).map((name) => [name, tool(name, SERVICES[name].full, () => {
  setService(name);
  if (!OF_SERVICE.includes(current.name)) go('home');
}, 'button', { hidden: true })]);
const gear = entry('Настройки', 'settings', () => openSettings(settings.hidden));
$('pages').append(...sections.map(([, button]) => button));
$('services').append(...services.map(([, button]) => button));
$('more').append(gear, h('div.foot', entry('О приложении', 'info', about), scheme));

function drawSide() {
  const mark = (button, on) => {
    button.classList.toggle('on', on);
    button.ariaCurrent = on ? 'page' : null;
  };
  for (const [name, button] of sections) mark(button, settings.hidden && name === (SECTION[current.name] ?? current.name));
  mark(gear, !settings.hidden);
  $('services').hidden = enabled().length < 2;
  for (const [name, button] of services) {
    button.hidden = !state.settings[name];
    button.classList.toggle('on', name === state.service);
    button.ariaPressed = `${name === state.service}`;
  }
  // After a click the space key pauses the music and does not press the button again.
  document.querySelector('#side button:focus:not(:focus-visible)')?.blur();
}

on('service', () => {
  if (OF_SERVICE.includes(current.name)) show();
  else drawSide();
});
// Another account changes any page: the search shows its results and errors too.
on('signed', () => show());
on('settings', () => {
  // The service that was switched off falls silent and gives its place to another one.
  if (player.playing && !state.settings[serviceOf(player.track)]) sound.toggle();
  if (!state.settings[state.service] && enabled().length) setService(enabled()[0]);
  drawSide();
});
let offline;
on('settings', () => {
  if (offline !== undefined && offline !== state.settings.offline) {
    if (!state.settings.offline) checkAccounts();
    show();
  }
  offline = state.settings.offline;
});

/* Search: some pages are filtered while the user types, elsewhere the services are asked once the typing stops. */
let typing;
function find(entered) {
  clearTimeout(typing);
  const text = query.value.trim();
  if (FILTERED[current.name]) emit('query', entered);
  else if (text.length > 1 && (current.name !== 'search' || current.params.query !== text)) go('search', { query: text, tab: current.params.tab });
}
query.addEventListener('input', () => {
  $('clear').hidden = !query.value;
  clearTimeout(typing);
  if (!query.value && current.name === 'search') goBack();
  else typing = setTimeout(find, FILTERED[current.name] ? 120 : 700);
});
query.addEventListener('keydown', (event) => {
  if (event.key === 'Enter') find(true);
  if (event.key === 'Escape') $('clear').click();
});
$('clear').onclick = () => {
  query.value = '';
  query.dispatchEvent(new Event('input'));
  query.focus();
};

/* Settings and accounts */
const drawSettings = panels.settings(settings, { close: () => openSettings(false) });
function openSettings(open) {
  settings.hidden = !open;
  if (open) drawSettings();
  drawSide();
}
$('profile').onclick = (event) => menu(event, [
  ...enabled().map((name) => ({ name: `${SERVICES[name].name}: ${signedAs(name)}`, icon: name, run: () => openSettings(true) })),
  null, { name: 'Настройки', icon: 'settings', run: () => openSettings(true) }]);

function about() {
  const dialog = h('dialog', { 'aria-label': 'О приложении', onclose: () => dialog.remove() }, h('form.about-app', { method: 'dialog' },
    h('img', { src: 'logo.png', alt: '' }), h('h2', { style: 'margin:0' }, `MusicHub ${state.version}`), h('p', 'VK, Яндекс Музыка и YouTube в одном окне'),
    h('p', { style: 'font-size:12.5px;color:var(--dim)' }, 'Неофициальный клиент. Оригиналы без цензуры — из открытой базы F_ckCensor, иконки — Material Symbols и Lucide.'),
    h('div.buttons', h('button.quiet', { type: 'button', onclick: () => invoke('open_page').catch(complain) }, icon('external-link'), 'Страница проекта'), h('button.main', 'Закрыть'))));
  document.body.append(dialog);
  dialog.showModal();
}

/* Players */
const drawFull = panels.full(full, { close: () => openFull(false), mini: () => setMini(!document.body.classList.contains('mini')), screen: async () => frame.setFullscreen(!(await frame.isFullscreen())) });
/** Its words of the song are there unless it is the `small` one. */
async function openFull(open, small = isMini()) {
  full.hidden = !open;
  sound.showWords(open && !small);
  if (open) drawFull();
  else if (await frame.isFullscreen()) frame.setFullscreen(false);
}
panels.bar($('bar'), { open: () => openFull(true), mini: () => setMini(true) });

/** The small player is the player over the whole window, made small; from the bar it opens and closes together with it. */
let overPages = false;
const isMini = () => document.body.classList.contains('mini');
async function setMini(on) {
  if (on) overPages = full.hidden;
  if (on && overPages) await openFull(true, true);
  document.body.classList.toggle('mini', on);
  emit('mini');
  await invoke('set_mini', { on }).catch(complain);
  if (!on && overPages) openFull(false);
  sound.showWords(!full.hidden && !on);
}
// All of it can be dragged, but for the buttons, and a double click brings the big window back.
addEventListener('mousedown', (event) => {
  if (!isMini() || event.button || event.target.closest('button, input')) return;
  event.stopImmediatePropagation();
  event.preventDefault();
  if (event.detail === 2) setMini(false);
  else frame.startDragging();
}, true);

/* Window and keys */
$('minimize').onclick = () => frame.minimize();
$('maximize').onclick = () => frame.toggleMaximize();
$('close').onclick = () => frame.close();
addEventListener('contextmenu', (event) => event.target.matches('input') || event.preventDefault());
addEventListener('mouseup', (event) => {
  if (![3, 4].includes(event.button)) return;
  event.preventDefault();
  step(event.button === 4);
});
addEventListener('keydown', (event) => {
  const { key, ctrlKey, altKey } = event;
  const free = !event.target.closest('input, button, dialog, [tabindex="0"]');
  if (ctrlKey && key === 'f') {
    if (isMini()) setMini(false);
    openFull(false);
    query.focus();
    query.select();
  } else if (ctrlKey && key === 'ArrowRight' && event.target !== query) sound.next();
  else if (ctrlKey && key === 'ArrowLeft' && event.target !== query) sound.previous();
  // The program of a mouse may send keys instead of its side buttons.
  else if (key === 'BrowserBack' || (altKey && key === 'ArrowLeft')) step(false);
  else if (key === 'BrowserForward' || (altKey && key === 'ArrowRight')) step(true);
  else if (key === ' ' && free) sound.toggle();
  else if (key === 'Escape' && !full.hidden && !document.querySelector('dialog, .menu')) isMini() ? setMini(false) : openFull(false);
  // The browser would reload or print the app.
  else if (key !== 'F5' && !(ctrlKey && ['r', 'p', 'j', 'g', 'u', 's'].includes(key))) return;
  event.preventDefault();
});
on('state', () => document.body.classList.toggle('paused', !player.playing));
on('state track', () => invoke('report', { playing: player.track ? player.playing : null }));
listen('toggle', sound.toggle);
on('track', () => {
  sound.describe();
  const { track } = player;
  frame.setTitle(track ? `${track.title} — ${track.artist}` : 'MusicHub');
});

/* Start */
setLook({});
const kept = await invoke('start', { agent: navigator.userAgent });
Object.assign(state, { version: kept.version, settings: kept.settings, playlists: kept.playlists });
await refreshSaved(kept.saved);
sound.restore();
emit('settings');
go('home');
listen('progress', ({ payload }) => {
  state.coming.set(payload.key, payload.part);
  emit('progress', payload);
});
listen('saved', () => refreshSaved());
listen('originals', markOriginals);
markOriginals();
if (!state.settings.offline) checkAccounts();
update.watch();
