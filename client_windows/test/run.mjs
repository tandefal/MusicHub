/** Checks the interface in a headless browser with a fake core: `./build.sh ui`. `pictures` as an argument also takes shots
 *  of the main screens into dist/pictures. */
import { spawn } from 'node:child_process';
import { globSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { extname } from 'node:path';
import { connect, wait } from './cdp.mjs';

const UI = new URL('../ui/', import.meta.url);
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.wav': 'audio/wav' };

/** Twenty seconds of a tone. */
function sound() {
  const rate = 8000;
  const samples = rate * 20;
  const wav = Buffer.alloc(44 + samples * 2);
  wav.write('RIFF    WAVEfmt ', 0);
  wav.writeUInt32LE(36 + samples * 2, 4);
  [[16, 4], [1, 2], [1, 2], [rate, 4], [rate * 2, 4], [2, 2], [16, 2]].reduce((at, [value, size]) => wav.writeUIntLE(value, at, size), 16);
  wav.write('data', 36);
  wav.writeUInt32LE(samples * 2, 40);
  for (let at = 0; at < samples; at++) wav.writeInt16LE(Math.sin((at / rate) * 2 * Math.PI * 220) * 9000, 44 + at * 2);
  return wav;
}

const wav = sound();
const server = createServer((request, response) => {
  const path = new URL(request.url, 'http://ui').pathname;
  let body;
  try {
    body = path === '/sound.wav' ? wav : path === '/core.js' ? readFileSync(new URL('core.js', import.meta.url)) : readFileSync(new URL(`.${path === '/' ? '/index.html' : path}`, UI));
  } catch {
    return response.writeHead(404).end();
  }
  if (path === '/' || path.endsWith('.html')) body = body.toString().replace('<link', '<script src="/core.js"></script><link');
  const range = /bytes=(\d+)-/.exec(request.headers.range ?? '');
  const headers = { 'Content-Type': TYPES[extname(path)] ?? 'text/html', 'Accept-Ranges': 'bytes' };
  if (range) response.writeHead(206, { ...headers, 'Content-Range': `bytes ${range[1]}-${body.length - 1}/${body.length}` }).end(body.subarray(Number(range[1])));
  else response.writeHead(200, headers).end(body);
}).listen(8080);

const [browser] = globSync('/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell');
const chrome = spawn(browser, ['--no-sandbox', '--remote-debugging-port=9333', '--use-angle=swiftshader', '--enable-unsafe-swiftshader', '--autoplay-policy=no-user-gesture-required', '--window-size=1200,740', 'about:blank'], { stdio: 'ignore' });
const page = await connect(9333);
// The smoke of the main page is heavy without a video card, and stands still for those who asked for less motion.
await page.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });

let failed = 0;
const check = (name, good, found = '') => {
  if (!good) failed++;
  console.log(good ? '  ok ' : ' BAD ', name, good ? '' : found);
};
const { run, until, click, key, type } = page;
const rows = () => run(`document.querySelectorAll('.row').length`);
const size = (width, height) => page.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
const menu = (name) => click('#pages button', name);
const look = (text) => run(`document.querySelector('#page').innerText`).then((all) => all.includes(text));
const open = async (search = '') => {
  await page.send('Page.navigate', { url: `http://127.0.0.1:8080/${search}` });
  await until(`!!document.querySelector('#page')?.childElementCount`);
  await run(`Promise.all([import('/player.js'), import('/store.js')]).then(([player, store]) => { window.P = player; window.S = store; })`);
};
const library = async () => {
  await menu('Моя музыка');
  await until(`document.querySelectorAll('.row').length > 50`);
};
const playing = (title) => until(`P.player.playing && P.player.track.title === ${JSON.stringify(title)}`);
/** The items of the menu that is open, the name over the page of a list and how far the page is scrolled. */
const names = () => run(`[...document.querySelectorAll('.menu button')].map((node) => node.innerText.trim()).join()`);
const title = (text) => until(`document.querySelector('.album h1')?.innerText === ${JSON.stringify(text)}`);
const top = () => run(`document.querySelector('#page').scrollTop`);

/** Places of the top strip that neither move the window nor are a control, by the rules of the drag script of Tauri. */
const dead = () => run(`(() => {
  const found = [];
  for (const y of [4, 14, 26]) for (let x = 6; x < innerWidth - 4; x += 12) {
    const first = document.elementFromPoint(x, y);
    let good = false;
    for (let node = first; node; node = node.parentElement) {
      const drag = node.getAttribute('data-tauri-drag-region');
      if (drag === null && !/^(BUTTON|INPUT|LABEL)$/.test(node.tagName)) continue;
      good = drag === null || drag === 'deep' || node === first;
      break;
    }
    if (!good) found.push(x + ',' + y + ' ' + (first.id || first.className || first.tagName));
  }
  return found.length ? found.length + ': ' + found.slice(0, 4).join(' | ') : '';
})()`);

const CHECKS = {
  async player() {
    await library();
    await click('.row', 'Новый день');
    await playing('Новый день');
    check('a row plays, and its list becomes the queue', await run(`P.player.queue.length === 200 && document.querySelector('.row.playing').innerText.includes('Новый день')`));
    await click('.row', 'Новый день');
    check('the second click pauses', !(await run(`P.player.playing`)));
    await click('#bar .round');
    await click('#bar [aria-label="Следующий трек"]');
    await playing('Там, где свет');
    await run(`P.jump(4), P.seek(9000)`);
    await playing('Путь домой');
    check('a seek while the track opens is kept', (await run(`P.player.position`)) >= 9000);
    await run(`P.toggleShuffle()`);
    check('shuffle keeps every track and does not touch the past', await run(`P.player.track.title === 'Путь домой' && P.player.queue.length === 200 && new Set(P.player.queue.map((track) => track.key)).size === 200 && P.player.queue[0].title === 'Вечное лето' && P.player.queue.some((track, at) => track.key !== S.list('vk', 'collection').tracks[at].key)`));
    await run(`P.toggleShuffle()`);
    check('without it the order returns', await run(`P.player.queue[P.player.at + 1].title === 'Далеко'`));
    await run(`window.brokenKey = P.player.queue[21].key; P.jump(20)`);
    await until(`P.player.playing`);
    await run(`P.seek(P.player.duration - 24000)`);
    await until(`P.player.at === 22 && P.player.playing`).then(() => check('a track that does not open is passed over', true), () => check('a track that does not open is passed over', false));
    await run(`P.jump(199)`);
    await until(`P.player.playing`);
    await run(`P.next(true)`);
    await until(`P.player.queue.length === 500 && P.player.at === 200 && P.player.playing`);
    check('the queue goes on with the next page of the list', true);
    await run(`P.jump(499)`);
    await until(`P.player.playing`);
    await run(`P.next(true)`);
    check('and stops at its end', !(await run(`P.player.playing`)));
    await run(`P.jump(1)`);
    await playing('Город за окном');
    await run(`P.toggle(), P.seek(5000)`);
    await open();
    // A start that plays nothing leaves the track for the one after it.
    await open();
    check('the next starts remember the track and its place', await run(`P.player.track?.title === 'Город за окном' && P.player.position === 5000 && !P.player.playing`), await run(`P.player.position`));
    await click('#bar .round');
    await until(`P.player.playing && P.player.position >= 5000`);
  },

  /** A button of a row does its own work and leaves the player alone, with nothing playing and on the row that plays. */
  async clicks() {
    const heard = () => run(`(({ track, playing }) => (track ? track.title + (playing ? ' plays' : ' is paused') : 'nothing plays'))(P.player)`);
    /** `work` counts what the button does: a click that misses it would leave the player alone too. */
    const quiet = async (name, where, work) => {
      const [before, done] = [await heard(), await run(work)];
      await click(where);
      await wait(300);
      check(`${before}, and ${name} of a row keeps it so`, (await heard()) === before && (await run(work)) === done + 1, `${await heard()}, did ${(await run(work)) - done}`);
      await key('Escape', 27);
    };
    const asked = (command) => `calls.filter(([name]) => name === '${command}').length`;
    const buttons = [['the heart', '.heart', asked('like')], ['the download', '[aria-label="Скачать"]', asked('save')], ['«⋯»', '[aria-label="Ещё"]', `document.querySelectorAll('.menu').length`]];
    await library();
    for (const [name, button, work] of buttons) await quiet(name, `.row:nth-child(4) ${button}`, work);
    await menu('Главная');
    await click('#query');
    await type('ночь');
    await until(`document.querySelectorAll('.group .row').length === 6`);
    await quiet('the plus', '.group .add', asked('like'));
    await run(`P.play(S.list('vk', 'search', 'ночь').tracks, 0, { title: 'Поиск' })`);
    await playing('Ночная тишина');
    await quiet('the plus', '.row.playing .add', asked('like'));
    await library();
    await run(`P.play(S.list('vk', 'collection').tracks, 1, { title: 'Моя музыка' })`);
    await playing('Город за окном');
    for (const [name, button, work] of buttons) await quiet(name, `.row.playing ${button}`, work);
    await click('.row.playing');
    check('a click on the row itself pauses', (await heard()) === 'Город за окном is paused', await heard());
    await click('.row.playing');
    await playing('Город за окном').then(() => check('and plays on', true), () => check('and plays on', false));
    await click('.row.playing');

    const menus = () => run(`document.querySelectorAll('.menu').length`);
    /** What a stray click would change: the music, the volume, the page, its place and what the core is asked. */
    const state = async () => `${await heard()}, ${await run(`[P.player.volume, calls.length, document.querySelector('#page').firstChild.id, document.querySelector('#page').scrollTop].join()`)}`;
    const aside = async (name, where, from = '.row:nth-child(2)', button = 'right') => {
      await run(`document.querySelector('#page').firstChild.id = 'here'`);
      await click(from, '', button);
      const [before, open] = [await state(), await menus()];
      // Neither the menu nor the bar may lie over what is meant to be under the click.
      const hit = await run(`((node) => { const { x, y, width, height } = node.getBoundingClientRect(); return node.contains(document.elementsFromPoint(x + width / 2, y + height / 2).find((other) => !other.matches('.pane'))); })(document.querySelector('${where}'))`);
      await click(where);
      await wait(200);
      check(`a click on ${name} beside a menu only closes it`, hit && open === 1 && !(await menus()) && (await state()) === before, `hit ${hit}, ${open} menu, ${before} → ${await menus()} menu, ${await state()}`);
    };
    const artist = async () => {
      await run(`S.emit('open', ['artist', { service: 'yandex', source: 'artist', id: '11', title: 'Снегири' }])`);
      await until(`document.querySelectorAll('.row').length === 100`);
    };
    // So tall that the bar covers none of it.
    await size(1200, 1100);
    await menu('Главная');
    await until(`document.querySelectorAll('.card').length > 5`);
    await aside('a card', '.card:nth-child(3) > button', '.card');
    await artist();
    await aside('a row', '.row:nth-child(4) .cover', '.row:nth-child(2) [aria-label="Ещё"]', 'left');
    for (const [name, where] of [['a row', '.row:nth-child(4) .cover'], ['a tile', '.shelf .tile'], ['a button', '.album .main'], ['a link', '.row > .dimmer + .dimmer a'], ['a slider', '#bar .volume input'], ['a note', '#toasts button']]) {
      await artist();
      if (name === 'a note') await run(`S.complain({ message: 'Проверка' }, () => S.invoke('saved'))`);
      await aside(name, where);
    }
    await artist();

    /** Whatever has closed the menu, nothing of it waits for the next click. */
    const works = async (after) => {
      const was = await run(`P.player.playing`);
      await click('.row:nth-child(4) .cover');
      await until(`P.player.playing !== ${was}`, 1500).then(() => check(`after ${after} the next click works`, true), async () => check(`after ${after} the next click works`, false, `${await menus()} menu`));
    };
    const open = () => click('.row:nth-child(2)', '', 'right');
    await works('a click beside a menu');
    await open();
    const [before, place] = [await state(), await run(`(({ right, top, bottom }) => ({ x: right - 6, y: (top + bottom) / 2 }))(document.querySelector('#page').getBoundingClientRect())`)];
    for (const type of ['mousePressed', 'mouseReleased']) await page.send('Input.dispatchMouseEvent', { type, ...place, button: 'left', clickCount: 1 });
    await wait(200);
    check('the scrollbar, which never tells of a click, does not differ', !(await menus()) && (await state()) === before, `${before} → ${await menus()} menu, ${await state()}`);
    await open();
    await click('.row:nth-child(4) .cover', '', 'right');
    check('the right button opens the menu of another row at once, and only that one', (await menus()) === 1 && (await names()).includes('К альбому «Проталины»'), `${await menus()} menu: ${await names()}`);
    await key('Escape', 27);
    await works('Esc');
    await open();
    await click('.album h1', '', 'right');
    check('and closes it where there is no other', !(await menus()));
    await works('the right button');
    await open();
    await click('.menu button', 'Играть следующим');
    await works('a choice');
    await open();
    // The strip at the top takes the press to move the window, and the page hears of no click.
    await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: 600, y: 8, button: 'left', clickCount: 1 });
    await key('Escape', 27);
    await works('a press without a click');

    await run(`document.querySelector('.row:nth-child(2) [aria-label="Ещё"]').focus()`);
    await key('Enter', 13);
    await key('ArrowDown', 40);
    await key('Enter', 13);
    check('the keyboard opens a menu and one more from it', (await menus()) === 1 && (await names()) === 'Избранное,Новый плейлист', `${await menus()} menu: ${await names()}`);
    await click('.row:nth-child(4) .cover');
    check('which a click closes too', !(await menus()));
    await works('a menu in a menu');
    await size(1200, 740);
  },

  async lists() {
    await library();
    await click('.row:nth-child(2) .heart');
    check('a heart is taken back', await run(`!S.isLiked({ key: '1_2' }) && calls.some(([name, args]) => name === 'like' && !args.add && args.copy === '1_2')`));
    await click('.row:nth-child(1) [aria-label="Скачать"]');
    await until(`!!document.querySelector('.row .ring')`);
    await until(`!!document.querySelector('.row:nth-child(1) [aria-label="Скачано"]')`);
    check('saving shows its progress and its end', true);
    await click('#query');
    await type('ещё трек 29');
    // 29, 129, 229 and 290 to 299.
    await until(`document.querySelectorAll('.row').length === 13`).then(() => check('the filter reaches pages that were not loaded', true), async () => check('the filter reaches pages that were not loaded', false, await rows()));
    await click('#clear');
    await wait(300);
    await click('.tools .quiet');
    await click('.menu button', 'По названию');
    await until(`document.querySelector('.row').innerText.includes('Ау')`);
    check('sorting works', await look('без цензуры'));
    await menu('Главная');
    await click('#query');
    await type('ночь');
    await until(`document.querySelectorAll('.group .row').length === 6`);
    check('the search asks all services by itself', true);
    await click('#query');
    await key('a', 65, 2);
    await type('страницы');
    await key('Enter', 13);
    await click('.tabs button', 'YouTube');
    await until(`document.querySelectorAll('.row').length >= 40`);
    for (let turn = 0; turn < 40 && (await rows()) < 100; turn++) {
      await run(`document.querySelector('#page').scrollTop = 1e6`);
      await wait(100);
    }
    check('scrolling brings every page once', (await rows()) === 100, await rows());
    await click('#clear');
    await wait(100);
    check('clearing the search returns to where it began', await run(`!!document.querySelector('.hero')`));
  },

  async playlists() {
    await library();
    await click('.tile.new');
    await key('a', 65, 2);
    await type('Проверка');
    await key('Enter', 13);
    await until(`document.querySelector('.album h1')?.innerText === 'Проверка'`);
    await library();
    await click('.row:nth-child(2) [aria-label="Ещё"]');
    await click('.menu button', 'Добавить в плейлист');
    await click('.menu button', 'Проверка');
    check('a track goes into a playlist', await run(`S.state.playlists[0].tracks.length === 1 && JSON.parse(sessionStorage.playlists)[0].title === 'Проверка'`));
    await click('.tile', 'Проверка');
    await click('.row', '', 'right');
    await click('.menu button', 'Убрать из плейлиста');
    check('and out of it', await look('В плейлисте пока пусто'));
  },

  /** From a search to an artist and an album and back, and the other ways to an artist. */
  async artists() {
    const asked = (source) => run(`JSON.stringify(calls.filter(([name, args]) => name === 'list' && args.source === '${source}').map(([, { service, query, cursor }]) => [service, query, cursor]))`);
    await click('#query');
    await type('снег');
    await until(`document.querySelectorAll('.group .row').length === 9`);
    check('a search shows artists over the tracks of each service that has them', await run(`[...document.querySelectorAll('.group')].map((group) => group.querySelectorAll('.tile.face').length).join() === '2,2,0' && [...document.querySelectorAll('.group')].every((group) => !group.querySelector('.tile') || group.querySelector('.tile').getBoundingClientRect().bottom <= group.querySelector('.row').getBoundingClientRect().top)`));
    check('a removed track cannot be liked', await run(`[...document.querySelectorAll('.group')[1].querySelectorAll('.row')].map((row) => !!row.querySelector('.add')).join() === 'false,true,true'`));
    await click('.tabs button', 'Яндекс');
    await until(`document.querySelectorAll('.row').length === 21`);
    check('the tab of a service shows its artists too', await run(`document.querySelectorAll('.tile.face').length === 2`));
    await click('.row:nth-child(2)', '', 'right');
    check('the menu of a track leads to its artist and its album', (await names()).includes('Мне нравится,К исполнителю Снегири,К альбому «Проталины»,Играть на колонке,Скачать'), await names());
    await key('Escape', 27);
    await click('.row', 'Снегопад', 'right');
    check('and to each of several, without a like for a removed track', (await names()).includes('плейлист…,К исполнителю Снегири,К исполнителю Мороз, Воевода,К альбому «Первый снег»,Играть на колонке,Скачать'), await names());
    await key('Escape', 27);
    await run(`document.querySelector('#page').scrollTop = 300`);
    const search = await top();
    // The mouse of these checks would scroll to what it clicks.
    await run(`document.querySelector('.tile.face').click()`);
    await title('Снегири');
    await until(`document.querySelectorAll('.row').length === 100`);
    check('an artist has a round picture, albums and tracks, the removed ones first', await run(`getComputedStyle(document.querySelector('.album .cover')).borderRadius === '50%' && document.querySelectorAll('.shelf .tile').length === 10 && document.querySelector('.album .about').innerText === 'Яндекс Музыка · 182 трека' && document.querySelector('.row').innerText.includes('Снегопад') && document.querySelector('.tile .count').innerText === '2024'`), await run(`document.querySelector('.album').innerText`));
    check('each artist of a row leads to a page of its own', await run(`[...document.querySelector('.row .dimmer').childNodes].map((node) => (node.nodeName === 'A' ? '[' + node.textContent + ']' : node.textContent)).join('') === '[Снегири] feat. [Мороз, Воевода]'`), await run(`document.querySelector('.row .dimmer').innerHTML`));
    await run(`document.querySelector('.shelf .line').scrollLeft = 400`);
    for (let turn = 0; turn < 40 && (await rows()) < 182; turn++) {
      await run(`document.querySelector('#page').scrollTop = 1e6`);
      await wait(60);
    }
    check('the next page keeps the albums where they were', (await rows()) === 182 && await run(`document.querySelector('.shelf .line').scrollLeft > 200`), await rows());
    await run(`document.querySelector('#page').scrollTop = 8000`);
    await run(`document.querySelector('.row:nth-child(150) .dimmer .artist').click()`);
    check('its own name leads nowhere from there', (await top()) === 8000);
    await run(`document.querySelector('.shelf .tile:nth-child(3)').click()`);
    await title('Первый снег');
    await until(`document.querySelectorAll('.row').length === 12`);
    check('an album has its year and tracks', await run(`document.querySelector('.album .about').innerText === 'Яндекс Музыка · 2019 · 12 треков'`), await run(`document.querySelector('.album .about').innerText`));
    await click('.row', 'Метель');
    await playing('Метель');
    await click('#bar .now');
    check('a removed track plays, and the player names the album', await run(`document.querySelector('#full .from').innerText.trim() === 'Альбом «Первый снег»' && document.querySelector('#full .heart').hidden && document.querySelector('#bar .heart').hidden`), await run(`document.querySelector('#full .from').innerText`));
    await click('#full .info .artist');
    await until(`document.querySelector('#full').hidden`);
    await title('Снегири');
    check('the name in the big player opens the artist and closes the player', true);
    await click('[aria-label="Назад"]');
    await title('Первый снег');
    // More than a minute later.
    await run(`S.list('yandex', 'artist', '11').at = 0`);
    await click('[aria-label="Назад"]');
    await until(`document.querySelector('#page').scrollTop === 8000`).then(() => check('back is at the same place of a long list', true), async () => check('back is at the same place of a long list', false, await top()));
    check('and the list is not asked for again', (await asked('artist')) === '[["yandex","11",null],["yandex","11","100"]]', await asked('artist'));
    await run(`document.querySelector('[aria-label="Назад"]').click()`);
    await until(`document.querySelectorAll('.tabs').length === 1 && document.querySelectorAll('.row').length === 21`);
    check('and then in the search, with its words in the field', (await top()) === search && await run(`document.querySelector('#query').value === 'снег'`), `${await top()} ${await run(`document.querySelector('#query').value`)}`);

    await click('#bar [aria-label="Маленький плеер поверх окон"]');
    check('the small player has no links', await run(`!document.querySelector('#full .info .artist') && document.querySelector('#full .info .by').innerText === 'Снегири'`));
    await click('[aria-label="Вернуть большое окно"]');

    await click('.tabs button', 'VK');
    await until(`document.querySelectorAll('.row').length === 20`);
    await click('.tile.face', 'Снегири');
    await until(`document.querySelectorAll('.row').length === 100`);
    await run(`window.silent = 'list'`);
    await run(`document.querySelector('#page').scrollTop = 1e6`);
    await until(`document.querySelector('.table .note')?.innerText.includes('Нет связи')`);
    check('a failure of the next page leaves the tracks', (await rows()) === 100 && await run(`!document.querySelector('.album .main').disabled`));
    await run(`window.silent = null`);
    await run(`document.querySelector('.table .note button').click()`);
    await until(`document.querySelectorAll('.row').length === 180`).then(() => check('and can be asked for again', true), async () => check('and can be asked for again', false, await rows()));
    await run(`document.querySelector('#page').scrollTop = 0`);
    await click('.album .main', 'Слушать');
    await run(`P.jump(99)`);
    await until(`P.player.playing`);
    await run(`P.next(true)`);
    await until(`P.player.at === 100 && P.player.playing`);
    check('the queue of an artist goes over the border of a page', await run(`P.player.queue.length === 180 && P.player.from.title === 'Исполнитель «Снегири»'`), await run(`P.player.queue.length + ' ' + P.player.from.title`));

    await library();
    await click('#query');
    await type('вечное');
    await until(`document.querySelectorAll('.row').length === 1`);
    await click('.row', 'Вечное лето', 'right');
    check('without a page of the artist the menu searches', (await names()).includes('Найти «Неизвестный исполнитель»') && !(await names()).includes('К исполнителю'), await names());
    await click('.menu button', 'Найти');
    await until(`document.querySelector('.tabs .on')?.innerText === 'VK' && document.querySelector('#query').value === 'Неизвестный исполнитель'`).then(() => check('in the service of the track', true), () => check('in the service of the track', false));
    await click('#clear');
    await until(`document.querySelector('#query').value === 'вечное' && document.querySelectorAll('.row').length === 1`).then(() => check('and back it filters my music as before', true), () => check('and back it filters my music as before', false));

    await menu('Главная');
    await click('#more button', 'Настройки');
    await click('#query');
    await type('снегопад');
    await key('Enter', 13);
    await click('.tabs button', 'Яндекс');
    await until(`document.querySelectorAll('.row').length === 21`);
    await click('[aria-label="Без цензуры"]');
    await until(`document.querySelectorAll('.row').length === 20 && !document.querySelector('.row').innerText.includes('Снегопад')`).then(() => check('without «Без цензуры» the removed tracks are gone', true), async () => check('without «Без цензуры» the removed tracks are gone', false, await rows()));
    await click('.tile.face', 'Снегири');
    await until(`document.querySelectorAll('.row').length === 100 && document.querySelectorAll('.shelf .tile').length === 9`).then(() => check('and so are the albums', true), () => check('and so are the albums', false));
    await click('[aria-label="Без цензуры"]');
    await until(`document.querySelector('.row')?.innerText.includes('Снегопад') && document.querySelectorAll('.shelf .tile').length === 10`).then(() => check('they come back with the switch', true), () => check('they come back with the switch', false));
    await click('.shelf .tile', 'Первый снег');
    await until(`document.querySelectorAll('.row').length === 12`);
    await click('[aria-label="Без цензуры"]');
    await until(`document.querySelector('.empty')?.innerText.includes('Треков здесь нет')`).then(() => check('nothing of a removed album stays without the switch', true), () => check('nothing of a removed album stays without the switch', false));
    await click('[aria-label="Без цензуры"]');
    await until(`document.querySelectorAll('.row').length === 12`);
    await click('[aria-label="Назад"]');
    await click('[aria-label="Офлайн-режим"]');
    await until(`document.querySelectorAll('.row.away').length === 100`);
    // Beside the settings the page is narrow, and the artists stand under the title.
    await click('.row .by .artist', 'Мороз, Воевода');
    await until(`document.querySelector('.empty')?.innerText.includes('Включён офлайн-режим')`).then(() => check('offline an artist can only explain itself', true), () => check('offline an artist can only explain itself', false));
    check('under its name', await run(`document.querySelector('.album h1').innerText === 'Мороз, Воевода'`));
  },

  /** An album opens from any track that knows it: by the name in the table and, where there is no such column, by the menu. */
  async albums() {
    const link = (album, row) => `.row:nth-child(${row}) [title="К альбому «${album}»"]`;
    const about = () => run(`document.querySelector('.album .about').innerText`);
    const many = (count) => until(`document.querySelectorAll('.row').length === ${count}`);
    const back = async (name, count, place) => {
      await click('[aria-label="Назад"]');
      await until(`document.querySelectorAll('.row').length === ${count} && document.querySelector('#page').scrollTop === ${place}`).then(() => check(name, true), async () => check(name, false, `${await rows()} at ${await top()}`));
    };
    const search = async () => {
      await click('#query');
      await type('снег');
      await until(`document.querySelectorAll('.group .row').length === 9`);
    };
    await search();
    await click('.tabs button', 'Яндекс');
    await many(21);
    await run(`document.querySelector('#page').scrollTop = 300`);
    await click('.row:nth-child(8)', '', 'right');
    const found = await top();
    await click('.menu button', 'К альбому «Проталины»');
    await title('Проталины');
    await many(10);
    check('a track of the search opens its album from the menu', (await about()) === 'Яндекс Музыка · 10 треков', await about());
    await back('back is the search at the same place', 21, found);

    await run(`document.querySelector('.tile.face').click()`);
    await many(100);
    await run(`document.querySelector('#page').scrollTop = 1500`);
    await click(link('Проталины', 26));
    await title('Проталины');
    await many(10);
    check('the name of an album in the table opens it, and nothing plays', await run(`!P.player.track`));
    await run(`document.querySelector('.album').id = 'here'`);
    await click(link('Проталины', 3));
    check('its own name leads nowhere from there', await run(`!!document.querySelector('#here')`));
    await back('back is the artist at the same place', 100, 1500);
    await run(`document.querySelector('#page').scrollTop = 0`);
    await run(`document.querySelector('${link('Первый снег', 1)}').focus()`);
    await key('Enter', 13);
    await title('Первый снег');
    await many(12);
    check('Enter opens it too, here for a removed track', (await about()) === 'Яндекс Музыка · 12 треков', await about());

    await search();
    await click('.group .tile.face');
    await many(100);
    const cover = await run(`S.list('vk', 'artist', '11').tracks[2].cover`);
    check('a long name is cut', await run(`(({ scrollWidth, clientWidth }) => scrollWidth > clientWidth)(document.querySelector('${link('Полёт над замёрзшим озером. Юбилейное издание', 5)}').parentNode)`));
    await click(link('Проталины', 3));
    await title('Проталины');
    await many(10);
    check('VK does not name its album, so the page has the name and the cover of the track', (await about()) === 'VK Музыка · 10 треков' && await run(`document.querySelector('.album h1').innerText === 'Проталины' && document.querySelector('.album .cover img').src`) === cover, await run(`document.querySelector('.album').innerText`));
    await click('.album .main');
    await playing('С альбома 0');
    await click('[aria-label="Назад"]');
    await many(100);
    await click('#bar .now');
    check('it plays under that name', await run(`document.querySelector('#full .from').innerText.trim() === 'Альбом «Проталины»'`), await run(`document.querySelector('#full .from').innerText`));
    await click('#full [aria-label="Ещё"]');
    await click('.menu button', 'К альбому «Проталины»');
    await title('Проталины');
    check('the menu of the big player opens it and closes the player', await run(`document.querySelector('#full').hidden && P.player.playing`));

    await size(820, 560);
    await click('.row', '', 'right');
    check('a narrow window has no column with albums, but the menu has the way', await run(`!document.querySelector('${link('Проталины', 1)}').getClientRects().length`) && (await names()).includes('К альбому «Проталины»'), await names());
    await key('Escape', 27);
    await size(1200, 740);

    await library();
    check('a track without the id of its album names it in plain text', await run(`document.querySelector('.row > .dimmer + .dimmer').innerHTML === 'Альбом'`), await run(`document.querySelector('.row > .dimmer + .dimmer').innerHTML`));
    await click('.row', '', 'right');
    check('and has no way to it in the menu', (await names()).includes('Найти') && !(await names()).includes('К альбому'), await names());
  },

  async people() {
    const tiles = () => run(`[...document.querySelectorAll('.tile.face')].map((tile) => tile.innerText.replace(/\\n+/g, ': ') + (tile.disabled ? '!' : '')).join()`);
    const asked = (command) => run(`calls.filter(([name]) => name === '${command}').length`);
    await library();
    check('friends stand right after the likes', await run(`document.querySelector('.shelf .tile:nth-child(2)').innerText.trim().startsWith('Друзья')`));
    await click('.tile', 'Друзья');
    await until(`document.querySelectorAll('.tile.face').length === 5`);
    check('those with closed music are the last and cannot be opened', (await tiles()) === 'Анна Примерова,Борис Пустой,Вера Неизвестная,Анна Закрытая: Музыка закрыта!,Глеб Удалённый: Музыка закрыта!', await tiles());
    check('the field asks for a name or a link', await run(`document.querySelector('#query').placeholder === 'Имя или ссылка на страницу' && document.querySelector('#query').ariaLabel === 'Имя или ссылка на страницу' && document.querySelector('#pages .on').innerText.trim() === 'Моя музыка'`));
    await click('#query');
    await type('анна');
    await until(`document.querySelectorAll('.tile.face').length === 2`);
    check('and filters the friends while it is typed', (await asked('people')) === 0 && await look('Искать «анна» среди всех'));
    await key('a', 65, 2);
    await type('Анна');
    await key('Enter', 13);
    await until(`document.querySelector('#page h1').innerText === 'Люди VK' && document.querySelectorAll('.tile.face').length === 2`);
    check('Enter looks among all people', (await tiles()) === 'Анна Посторонняя,Анна Тайная: Музыка закрыта!', await tiles());
    await click('.tile.face', 'Анна Посторонняя');
    await until(`document.querySelector('.album h1')?.innerText === 'Анна Посторонняя' && document.querySelectorAll('.row').length === 30`);
    check('a person has playlists and tracks', await look('Для пробежки') && await run(`document.querySelector('.album .about').innerText === 'VK Музыка · 30 треков'`));
    await click('.row', 'Любимая 3');
    await playing('Любимая 3');
    await click('#bar .now');
    check('the player says whose music it is', await run(`document.querySelector('#full .from').innerText.trim() === 'Музыка: Анна Посторонняя'`), await run(`document.querySelector('#full .from').innerText`));
    await click('[aria-label="Свернуть плеер"]');
    await click('[aria-label="Назад"]');
    await until(`document.querySelector('#page h1').innerText === 'Люди VK' && document.querySelectorAll('.tile.face').length === 2`);
    check('back returns to the people found', (await run(`document.querySelector('#query').value`)) === 'Анна' && (await asked('people')) === 1);
    await click('#query');
    await key('a', 65, 2);
    await type('vk.com/primer');
    await until(`document.querySelector('.note')?.innerText.includes('Среди друзей никого не нашли')`);
    await click('.tools button', 'Искать «vk.com/primer» среди всех');
    await until(`document.querySelector('.tile.face')?.innerText.includes('Полина Поссылке')`).then(() => check('a link leads to its person', true), () => check('a link leads to its person', false));
    await click('#query');
    await key('a', 65, 2);
    await type('никто');
    await key('Enter', 13);
    await until(`document.querySelector('.empty')?.innerText.includes('Никого не нашли')`);
    await click('#clear');
    await until(`document.querySelectorAll('.tile.face').length === 5`);
    check('without words there are the friends again, asked for once', (await asked('friends')) === 1, await asked('friends'));
    await click('.tile.face', 'Вера Неизвестная');
    await until(`document.querySelector('.empty')?.innerText.includes('Музыка закрыта')`);
    check('music that turns out to be closed says so, without a button', await run(`!document.querySelector('.empty button') && !document.querySelector('.empty').innerText.includes('не отвечает')`), await run(`document.querySelector('.empty').innerText`));
    await click('[aria-label="Назад"]');
    await click('.tile.face', 'Борис Пустой');
    await until(`document.querySelector('.empty')?.innerText.includes('Треков здесь нет')`);
    await open();
    await run(`window.silent = 'friends'`);
    await library();
    await click('.tile', 'Друзья');
    await until(`document.querySelector('.empty')?.innerText.includes('VK не ответил')`);
    await run(`window.silent = null`);
    await click('.empty button', 'Повторить');
    await until(`document.querySelectorAll('.tile.face').length === 5`).then(() => check('a failure of VK can be asked over', true), () => check('a failure of VK can be asked over', false));
    await click('#more button', 'Настройки');
    await click('[aria-label="Офлайн-режим"]');
    await click('.tile.face', 'Анна Примерова');
    await until(`document.querySelector('.empty')?.innerText.includes('Включён офлайн-режим')`).then(() => check('offline people say so', true), () => check('offline people say so', false));
    await open('?guest');
    await menu('Моя музыка');
    await until(`document.querySelector('#page').innerText.includes('Войдите в VK')`);
    check('a guest has no friends', !(await look('Друзья')));
  },

  /** The side buttons of a mouse and the keys that stand for them. */
  async steps() {
    const side = (button) => click('body', '', button);
    /** The section or the name of the page inside of it, and the words in the field. */
    const where = () => run(`[document.querySelector('.album h1')?.innerText ?? document.querySelector('#pages .on')?.innerText, document.querySelector('#query').value].join()`);
    const lands = async (name, place) => {
      for (let turn = 0; turn < 40 && (await where()) !== place; turn++) await wait(50);
      check(name, (await where()) === place, await where());
    };
    await library();
    await click('#query');
    await type('вечное');
    await until(`document.querySelectorAll('.row').length === 1`);
    await menu('Чарты');
    await side('back');
    await lands('the side button of a mouse leads back to the page as it was left', 'Моя музыка,вечное');
    await side('forward');
    await lands('and the other one forward', 'Чарты,');
    await side('back');
    await menu('Загрузки');
    await menu('Загрузки');
    await side('forward');
    await lands('a new page ends the way forward', 'Загрузки,');
    await side('back');
    await lands('the section that is open already is no step', 'Моя музыка,вечное');
    await key('ArrowRight', 39, 1);
    await lands('Alt with an arrow does the same', 'Загрузки,');
    await key('BrowserBack', 166);
    await lands('and so do the keys of a browser', 'Моя музыка,вечное');
    await menu('Главная');
    await click('#query');
    await type('снег');
    await until(`document.querySelectorAll('.group .row').length === 9`);
    await click('#clear');
    await lands('an emptied search gives the page back', 'Главная,');
    await side('forward');
    await lands('and comes back with its words', ',снег');

    await library();
    await click('.row', 'Новый день');
    await playing('Новый день');
    await run(`window.icons = [...document.querySelectorAll('#side svg')]`);
    await click('#services button:nth-child(2)');
    await click('#services button');
    await click('#more button', 'Настройки');
    await click('#more button', 'Настройки');
    await menu('Чарты');
    check('the menu marks the page and keeps its icons, so nothing blinks', await run(`icons.length === 11 && [...document.querySelectorAll('#side svg')].every((icon, at) => icon === icons[at]) && [...document.querySelectorAll('#side .on')].map((button) => button.title).join() === S.SERVICES.vk.full + ',Чарты' && document.querySelectorAll('#side [aria-current]').length === 1`), await run(`icons.length + ' ' + [...document.querySelectorAll('#side .on')].map((button) => button.title).join()`));
    await key(' ', 32);
    check('after a click on it the space key pauses', !(await run(`P.player.playing`)) && (await where()) === 'Чарты,', await where());
    await key(' ', 32);
    await until(`P.player.playing`);
    await side('back');
    await until(`document.querySelectorAll('.row').length > 50`);
    for (const [name, show, shown] of [
      ['the settings', () => click('#more button', 'Настройки'), '#settings:not([hidden])'],
      ['a menu', () => click('.row', 'Новый день', 'right'), '.menu'],
      ['a dialog', () => click('#more button', 'О приложении'), 'dialog'],
      ['the small player', () => click('#bar [aria-label="Маленький плеер поверх окон"]'), 'body.mini'],
      ['the big player', () => click('#bar .now'), '#full:not([hidden])'],
    ]) {
      const open = () => run(`!!document.querySelector('${shown}')`);
      await show();
      const was = await open();
      await side('back');
      check(`back closes ${name} and leaves the page`, was && !(await open()) && (await where()) === 'Моя музыка,', `${was} ${await open()} ${await where()}`);
    }
    await click('#bar .now');
    await click('[aria-label="Эквалайзер"]');
    await side('forward');
    await side('back');
    check('the equalizer closes before the player', await run(`document.querySelector('.sound').hidden && !document.querySelector('#full').hidden`));
    await side('back');
    await side('forward');
    await lands('forward waits until nothing lies over the page', 'Чарты,');

    await library();
    await click('.tile.new');
    await key('a', 65, 2);
    await type('Лишний');
    await key('Enter', 13);
    await title('Лишний');
    await menu('Плейлисты');
    await click('.tile', 'Лишний');
    await title('Лишний');
    await click('[aria-label="Удалить плейлист"]');
    await click('dialog .main');
    await until(`!document.querySelector('.album')`);
    for (let turn = 0; turn < 3; turn++) await side('back');
    await lands('the way back passes a playlist that is no more', 'Моя музыка,');
  },

  /** «Играть на колонке»: the speaker is one more output of the same player. */
  async speakers() {
    const asked = (name) => run(`calls.filter(([call]) => call === '${name}').map(([, args]) => args)`);
    /** A pause and a leave also carry the number of the play they are about. */
    const orders = async () => (await asked('speaker_order')).map(({ order }) => ['pause', 'leave'].find((name) => name in order) ?? JSON.stringify(order)).join();
    const plays = async () => (await asked('speaker_play')).map(({ track, at }) => [track.title, at]);
    const panel = () => run(`document.querySelector('.speakers')?.innerText ?? ''`);
    const offers = () => run(`[...document.querySelectorAll('.speakers :is(label, button)')].map((node) => node.innerText.trim()).join()`);
    /** The tone of the checks is in the spectrum only while the computer itself plays. */
    const sounds = () => run(`P.spectrum(24).some((value) => value > 0)`);
    const level = () => run(`document.querySelector('#bar .volume input').value`);
    const place = () => run(`P.player.position`);
    const on = (title, name = 'Гостиная') => until(`P.player.speaker?.name === '${name}' && P.player.playing && !P.player.waiting && P.player.track.title === '${title}'`);
    const near = (value, wanted, room = 1500) => value >= wanted && value < wanted + room;

    await until(`!!S.state.accounts.yandex`);
    await library();
    await run(`P.setVolume(0.8)`);
    await click('.row', 'Новый день');
    await playing('Новый день');
    await run(`P.seek(9000)`);
    await until(`P.spectrum(24).some((value) => value > 0)`);
    await click('#bar .speaker');
    check('the panel looks for the speakers', (await panel()).includes('Компьютер и колонка должны быть в одной сети') && await run(`!!document.querySelector('.speakers .spin')`), await panel());
    await until(`document.querySelectorAll('.speakers label').length === 2`);
    check('and offers to go on there or to begin anew', (await offers()) === 'Лайт,Гостиная,Продолжить на колонке,Играть на колонке с начала', await offers());
    const box = await run(`(({ top, bottom, right }) => [top >= 8, bottom <= document.querySelector('#bar .speaker').getBoundingClientRect().top, right <= innerWidth])(document.querySelector('.speakers').getBoundingClientRect())`);
    check('over its button', box.every(Boolean), box);
    await click('.speakers label', 'Гостиная');
    await click('.speakers button', 'Продолжить на колонке');
    await on('Новый день');
    const [first] = await plays();
    check('the track goes on there from its place', first[0] === 'Новый день' && near(first[1], 9000, 4000) && JSON.stringify(await asked('play_on')) === '[{"id":"S2"}]', `${first} ${JSON.stringify(await asked('play_on'))}`);
    check('and the computer is silent', !(await sounds()) && !(await panel()));
    check('it is seen where the music plays', await run(`document.querySelector('#bar .now').innerText.includes('Играет на «Гостиная»') && document.querySelector('#bar .speaker').classList.contains('on') && document.querySelector('#bar .speaker').title === 'Играет на «Гостиная»'`), await run(`document.querySelector('#bar .now').innerText`));
    check('the slider shows how loud the speaker is', (await level()) === '40', await level());
    check('the tray knows that it plays', await run(`calls.findLast(([name]) => name === 'report')[1].playing`));

    await click('#bar .round');
    const paused = await place();
    await wait(300);
    check('a pause stops the speaker and the place', (await orders()) === 'pause' && !(await run(`P.player.playing`)) && (await place()) === paused, `${await orders()} ${paused} ${await place()}`);
    await run(`P.seek(60000)`);
    await click('#bar .round');
    await on('Новый день');
    check('it goes on from where the user has moved it meanwhile', (await plays()).at(-1)[1] === 60_000 && (await orders()) === 'pause', `${await plays()} ${await orders()}`);
    await run(`P.seek(100000)`);
    await wait(300);
    check('a seek moves the speaker', (await orders()).endsWith('{"seek":100000}') && near(await place(), 100_000), `${await orders()} ${await place()}`);

    await run(`P.setVolume(0.7)`);
    await click('#bar .volume button');
    check('the volume is that of the speaker', (await orders()).endsWith('{"turn":0.7},{"turn":0}'), await orders());
    await run(`tell('speaker', { volume: 0.2 })`);
    check('and follows it when somebody says so aloud', (await level()) === '20' && !(await run(`P.player.muted`)), await level());

    const before = (await plays()).length;
    await run(`P.seek(P.player.duration - 700)`);
    await on('Там, где свет');
    check('after the end the next track follows by itself, opened before', (await plays()).length === before + 1 && (await plays()).at(-1)[1] === 0 && !(await orders()).includes('leave')
      && await run(`calls.findIndex(([name, args]) => name === 'prepare' && args.track.title === 'Там, где свет') < calls.findLastIndex(([name]) => name === 'speaker_order')`) === false, `${await plays()} ${await orders()}`);
    await click('#bar [aria-label="Следующий трек"]');
    await on('Путь домой');
    check('and the button changes the track there', (await orders()).endsWith('leave') && (await plays()).at(-1)[0] === 'Путь домой');
    await run(`P.turnRepeat(), P.turnRepeat(), P.seek(P.player.duration - 400)`);
    await until(`calls.filter(([name, args]) => name === 'speaker_play' && args.track.title === 'Путь домой').length === 2`);
    await on('Путь домой');
    check('a repeated track plays there again', (await plays()).at(-1)[1] === 0);
    await run(`P.turnRepeat()`);

    await run(`P.seek(50000)`);
    await wait(250);
    await run(`speaker.go('paused')`);
    check('a pause by voice is a pause here', !(await run(`P.player.playing`)) && near(await place(), 50_000));
    await run(`tell('toggle')`);
    await on('Путь домой');
    await run(`window.deafKey = P.player.queue[P.player.at + 1].key, P.next(true)`);
    await on('Ау');
    check('a track the speaker does not begin is passed over', (await plays()).slice(-2).map(([title]) => title).join() === 'Далеко,Ау', `${await plays()}`);
    await run(`P.seek(30000), speaker.go('lost', 30000)`);
    await until(`calls.some(([name, args]) => name === 'prepare' && args.fresh)`);
    await on('Ау');
    check('one that breaks off goes on from its place with a new link', near((await plays()).at(-1)[1], 30_000), `${(await plays()).at(-1)}`);

    const quiet = await orders();
    await click('#bar .now');
    check('the big player says where the music is', await run(`document.querySelector('#full .from').innerText.includes('Играет на «Гостиная»')`), await run(`document.querySelector('#full .from').innerText`));
    await click('[aria-label="Свернуть плеер"]');
    await click('#bar [aria-label="Маленький плеер поверх окон"]');
    await click('[aria-label="Вернуть большое окно"]');
    check('the screen of the speaker has the words while the big player has them, and the small one has none', !quiet.includes('words') && (await orders()) === `${quiet},{"words":true},{"words":false}`, (await orders()).slice(quiet.length));
    await click('#bar .now');
    await click('#full .bottom .speaker');
    await until(`document.querySelectorAll('.speakers label').length === 2`);
    check('for the speaker that plays there is the way back', (await offers()) === 'Лайт,Гостиная,Играть на колонке с начала,Вернуть на компьютер' && (await panel()).includes('Сейчас играет на «Гостиная»') && await run(`document.querySelector('.speakers :checked').closest('label').innerText.trim() === 'Гостиная'`), await panel());
    await key('ArrowUp', 38);
    check('the keyboard picks another one', (await panel()).includes('Продолжить на колонке') && await run(`document.activeElement === document.querySelector('.speakers :checked') && document.activeElement.closest('label').innerText.trim() === 'Лайт'`), await panel());
    await key('Escape', 27);
    check('and Esc closes only the panel', !(await panel()) && await run(`!document.querySelector('#full').hidden`));
    // The sound of the computer is only twenty seconds long.
    await run(`P.seek(6000), window.silent = 'speakers'`);
    await click('#full .bottom .speaker');
    await until(`document.querySelector('.speakers .trouble')`);
    await run(`window.silent = null`);
    const there = await place();
    await click('.speakers button', 'Вернуть на компьютер');
    await until(`!P.player.speaker && P.player.playing && P.spectrum(24).some((value) => value > 0)`);
    check('the track comes back from its place, even when the list of speakers does not load', near(await place(), there, 4000) && JSON.stringify((await asked('play_on')).at(-1)) === '{"id":null}', `${there} ${await place()}`);
    check('as loud as the computer was, and nothing says «колонка» any more', (await level()) === '80' && await run(`!document.querySelector('.there') && !document.querySelector('.speaker.on')`), await level());
    await click('[aria-label="Свернуть плеер"]');

    await open();
    await library();
    await click('.row', 'Город за окном');
    await playing('Город за окном');
    await run(`window.silent = 'play_on'`);
    await click('#bar .speaker');
    await until(`document.querySelectorAll('.speakers label').length === 2`);
    check('the speaker used last is picked', await run(`document.querySelector('.speakers :checked').closest('label').innerText.trim() === 'Гостиная'`));
    await click('.speakers button', 'Играть на колонке с начала');
    await until(`document.querySelector('.speakers .trouble')?.innerText.includes('не отвечает')`);
    check('one that does not answer leaves everything as it was', (await sounds()) && !(await run(`P.player.speaker`)) && (await panel()).includes('Продолжить на колонке'), await panel());
    await run(`window.silent = 'asleep'`);
    await click('.speakers button', 'Продолжить на колонке');
    await wait(300);
    const calls = await run(`!!document.querySelector('.speakers .spin') && document.querySelectorAll('.speakers :disabled').length === 2`);
    await key('Escape', 27);
    await wait(100);
    check('who closes the panel does not wait for the speaker any more', calls && (await asked('hang_up')).length === 1 && !(await run(`P.player.speaker`)) && (await sounds()) && await run(`!document.querySelector('#toasts > div')`));
    await run(`window.silent = 'speakers'`);
    await click('#bar .speaker');
    await until(`document.querySelector('.speakers .trouble')`);
    check('without the internet the panel says so', (await panel()).includes('Не удалось получить список колонок. Нет связи'), await panel());
    await run(`window.silent = null, window.speakers = []`);
    await click('.speakers button', 'Повторить');
    await until(`document.querySelector('.speakers .trouble')?.innerText.includes('нет колонок')`).then(() => check('and asks again', true), () => check('and asks again', false));
    await key('Escape', 27);
    // The big player is open when the speaker takes over the track the last start has left.
    await open();
    await until(`!!S.state.accounts.yandex`);
    await click('#bar .now');
    await click('#full .bottom .speaker');
    await until(`document.querySelectorAll('.speakers label').length === 2`);
    await click('.speakers button', 'Продолжить на колонке');
    await on('Город за окном');
    check('a speaker that comes later hears of the words, too', (await orders()) === '{"words":true}' && await run(`calls.findIndex(([name]) => name === 'speaker_order') < calls.findIndex(([name]) => name === 'speaker_play')`), await orders());

    // Nothing has played yet.
    await run(`localStorage.removeItem('player')`);
    await open();
    await until(`!!S.state.accounts.yandex`);
    await library();
    await click('.row', 'Путь домой', 'right');
    await click('.menu button', 'Играть на колонке');
    await until(`document.querySelectorAll('.speakers label').length === 2`);
    check('the menu of a track asks only for the speaker', (await offers()) === 'Лайт,Гостиная,Играть на колонке', await offers());
    await click('.speakers label', 'Лайт');
    await click('.speakers button', 'Играть на колонке');
    await on('Путь домой', 'Лайт');
    check('it plays there with its list', JSON.stringify(await plays()) === '[["Путь домой",0]]' && await run(`P.player.queue.length === 200 && P.player.at === 4`), JSON.stringify(await plays()));
    await click('.row', 'Вечное лето');
    await on('Вечное лето', 'Лайт').then(() => check('and a click on another track stays there', true), () => check('and a click on another track stays there', false));
    await run(`S.state.accounts.yandex = null, S.emit('accounts')`);
    check('without the account the way back stays', await run(`!document.querySelector('#bar .speaker').hidden`));
    await run(`P.seek(5000)`);
    await wait(250);
    await run(`tell('speaker', 'gone')`);
    check('a speaker that is gone says so', await run(`document.querySelector('#toasts').innerText.includes('Колонка «Лайт» не отвечает. Трек ждёт на компьютере')`), await run(`document.querySelector('#toasts').innerText`));
    await until(`!P.player.waiting`);
    check('and the track waits here in its place', !(await run(`P.player.playing || P.player.speaker`)) && near(await place(), 5_000) && await run(`document.querySelector('#bar .speaker').hidden`), await place());
    await click('#bar .round');
    await until(`P.spectrum(24).some((value) => value > 0)`).then(() => check('until it is wanted', true), () => check('until it is wanted', false));

    await open('?guest');
    await click('#query');
    await type('ночь');
    await until(`document.querySelectorAll('.group .row').length > 0`);
    await click('.group .row', '', 'right');
    check('without a sign-in to Yandex there is nothing of this', !(await names()).includes('колонке') && await run(`[...document.querySelectorAll('.speaker')].every((button) => button.hidden)`), await names());
  },

  async settings() {
    await click('#more button', 'Настройки');
    const before = await run(`calls.length`);
    await click('[aria-label="Офлайн-режим"]');
    await library().catch(() => {});
    check('offline asks no service', await run(`!calls.slice(${before}).some(([name]) => ['list', 'playlists', 'account'].includes(name))`));
    check('and explains itself', await look('Включён офлайн-режим'));
    await click('[aria-label="Офлайн-режим"]');
    await until(`document.querySelectorAll('.row').length > 50`);
    await click('#settings [aria-label="Яндекс Музыка"]');
    await until(`document.querySelectorAll('#services button:not([hidden])').length === 2`).then(() => check('a service that is off leaves the menu', true), () => check('a service that is off leaves the menu', false));
    await click('.choice button', 'Светлая');
    check('the light scheme', await run(`document.documentElement.dataset.theme === 'light' && JSON.parse(localStorage.look).theme === 'light'`));
    await click('#more [aria-label="Тёмная тема"]');
    check('the menu turns it dark', await run(`document.documentElement.dataset.theme === 'dark' && document.querySelector('.choice .on + button').innerText.includes('Неон') && [...document.querySelectorAll('.choice .on')].some((button) => button.innerText.includes('Тёмная'))`));
    await click('#more [aria-label="Светлая тема"]');
    check('and light again', await run(`document.documentElement.dataset.theme === 'light' && !!document.querySelector('#more [aria-label="Тёмная тема"]')`));
    const looks = () => run(`(({ dataset, style }) => [dataset.style, style.getPropertyValue('--accent'), ...new Set([...document.querySelectorAll('use')].map((use) => use.getAttribute('href').split('-')[0]))].join())(document.documentElement)`);
    check('glass is the first theme', (await looks()) === 'glass,#2f6fe8,#glass', await looks());
    await click('.accents [title="Бирюзовый"]');
    await click('.choice button', 'Неон');
    check('the other theme has its own icons and accent', (await looks()) === 'neon,#7b5cfe,#neon', await looks());
    await click('.choice button', 'Жидкое стекло');
    check('and each remembers its accent', (await looks()) === 'glass,#00838f,#glass', await looks());
    check('an icon made anew is drawn at once, so nothing blinks', await run(`import('/dom.js').then(({ icon }) => {
      const node = icon('house');
      document.querySelector('#page').append(node);
      const { width } = node.firstChild.getBBox();
      node.remove();
      return width > 0;
    })`));
    const names = `Promise.all(['icons.svg', 'icons-glass.svg'].map((file) => fetch(file).then((answer) => answer.text()).then((text) => new Set([...text.matchAll(/symbol id="([^"]+)"/g)].map((found) => found[1])))))`;
    check('every icon on the screen is in both sets', await run(`${names}.then((sets) => [...document.querySelectorAll('use')].every((use) => sets.every((set) => set.has(use.getAttribute('href').replace(/^#[a-z]+-/, '')))))`));
  },

  /** The small player, the update and the sign-ins: what the page asks of the core. */
  async shell() {
    const asked = (name) => run(`JSON.stringify(calls.filter(([call]) => call === '${name}').map(([, args]) => args))`);
    check('the services stand over the pages as icons', await run(`(([services, pages]) => services.bottom <= pages.top)(['#services', '#pages'].map((id) => document.querySelector(id).getBoundingClientRect())) && [...document.querySelectorAll('#services button')].every((button) => !button.innerText && button.ariaLabel)`));
    await until(`S.state.accounts.vk === 'Иван Иванов'`);
    await run(`S.change({ offline: true })`);
    await run(`S.change({ offline: false })`);
    await click('#profile');
    check('after offline the sign-ins are known again', await run(`document.querySelector('.menu').innerText`).then((text) => text.includes('Иван Иванов') && text.includes('YouTube: вход не выполнен')), await run(`document.querySelector('.menu').innerText`));
    await key('Escape', 27);

    await library();
    await click('.row', 'Ау');
    await playing('Ау');
    check('the tray hears of the music', (await asked('report')).endsWith('{"playing":true}]'), await asked('report'));
    await run(`tell('toggle')`);
    await until(`!P.player.playing`);
    await until(`calls.findLast(([name]) => name === 'report')[1].playing === false`).then(() => check('and pauses it', true), () => check('and pauses it', false));
    await click('#bar [aria-label="Маленький плеер поверх окон"]');
    for (const [width, height] of [[360, 156], [440, 156], [440, 300], [700, 300]]) {
      await size(width, height);
      const cut = await run(`[...document.querySelectorAll('#full button, #full .volume input, #full h1, #full .by, .big .cover, .big .seek, .grip')].filter((node) => node.getClientRects().length).filter((node) => { const box = node.getBoundingClientRect(); return box.left < 0 || box.top < 0 || box.right > innerWidth || box.bottom > innerHeight; }).map((node) => node.className || node.tagName).join()`);
      check(`the small player fits into ${width}×${height}`, !cut, cut);
      const row = await run(`[...document.querySelectorAll('#full .keys :is(button, input)')].filter((node) => node.getClientRects().length).map((node) => node.getBoundingClientRect()).map(({ left, right }) => [left, right])`);
      check('and its buttons do not lie on each other', row.every(([left], at) => !at || left >= row[at - 1][1]) && row.length === (width < 430 ? 6 : 7), JSON.stringify(row));
    }
    await size(440, 156);
    const [speaker, level] = ['button', 'input'].map((part) => `#full .keys .volume ${part}`);
    /** The volume, whether it is off, and what the sliders of both players and the icon say. */
    const loud = () => run(`[P.player.volume, P.player.muted, document.querySelector('${level}').value, document.querySelector('#bar .volume input').value, document.querySelector('${speaker}').ariaLabel].join()`);
    await click(level);
    check('its slider sets the volume', (await loud()) === '0.5,false,50,50,Выключить звук', await loud());
    await click(speaker);
    check('its icon turns the sound off', (await loud()) === '0.5,true,0,0,Включить звук', await loud());
    await click(speaker);
    check('and on, as loud as before', (await loud()) === '0.5,false,50,50,Выключить звук', await loud());
    await run(`P.setVolume(1), document.querySelector('${level}').focus()`);
    await key('Home', 36);
    check('a slider at zero is silent too', (await loud()) === '0,false,0,0,Включить звук', await loud());
    await click(speaker);
    check('and the icon gives the sound back', (await loud()) === '0.5,false,50,50,Выключить звук', await loud());
    await size(360, 156);
    const { x, y } = await run(`(({ x, y }) => ({ x: x + 9, y: y + 9 }))(document.querySelector('${speaker}').getBoundingClientRect())`);
    await page.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: 0, deltaY: 120 });
    await until(`P.player.volume === 0.45`).then(() => check('in the narrowest window the wheel over the icon does it', true), async () => check('in the narrowest window the wheel over the icon does it', false, await loud()));
    await size(1200, 740);
    await click('[aria-label="Вернуть большое окно"]');
    await click('#bar [aria-label="Маленький плеер поверх окон"]');
    await key('Escape', 27);
    check('and gives the page back, by its button and by Esc', (await asked('set_mini')) === '[{"on":true},{"on":false},{"on":true},{"on":false}]' && await run(`document.querySelector('#full').hidden && !document.body.classList.contains('mini')`), await asked('set_mini'));

    check('the window moves by its top on a page', !(await dead()), await dead());
    await click('#bar .now');
    check('in the big player', !(await dead()), await dead());
    await click('[aria-label="Свернуть плеер"]');
    await click('#more button', 'Настройки');
    check('beside the settings', !(await dead()), await dead());
    await size(860, 600);
    check('and in a narrow window', !(await dead()), await dead());
    await size(820, 560);
    check('the smallest window has room for the whole menu', await run(`(({ scrollHeight, clientHeight, scrollWidth, clientWidth }) => scrollHeight <= clientHeight && scrollWidth <= clientWidth)(document.querySelector('#side'))`), await run(`(({ scrollHeight, clientHeight }) => scrollHeight + ' > ' + clientHeight)(document.querySelector('#side'))`));
    await size(1200, 740);
    await run(`(() => { const line = document.querySelector('[aria-label="Прозрачность маленького плеера"]'); line.value = 40; line.dispatchEvent(new Event('input')); line.dispatchEvent(new Event('change')); })()`);
    await until(`S.state.settings.miniFade === 40 && calls.some(([name, args]) => name === 'change' && args.settings.miniFade === 40)`);
    check('the slider shows the transparency and takes it back', (await asked('fade')) === '[{"percent":40},{"percent":0}]', await asked('fade'));

    check('without a new version there is no card', await run(`!document.querySelector('.update')`));
    await click('button.set', 'Проверить обновление');
    await until(`document.querySelector('#toasts').innerText.includes('Обновлений нет')`);
    await run(`window.newer = '9.1.0'`);
    await click('button.set', 'Проверить обновление');
    await click('button.set', 'Скачать обновление 9.1.0');
    await until(`document.querySelector('.update')?.innerText.includes('Версия 9.1.0')`);
    await click('.update .main');
    await until(`calls.some(([name]) => name === 'restart')`).then(() => check('a new version is found, downloaded and started', true), () => check('a new version is found, downloaded and started', false));
  },

  async windows() {
    const names = () => run(`[...document.querySelectorAll('.menu > *')].map((node) => node.innerText || '-').join()`);
    await page.send('Page.navigate', { url: 'http://127.0.0.1:8080/tray.html' });
    await until(`document.querySelectorAll('.menu button').length === 3`);
    check('the menu of the tray', (await names()) === 'Открыть,-,Пауза,-,Выход', await names());
    await run(`tell('playing', false)`);
    check('it knows of a pause', (await names()) === 'Открыть,-,Продолжить,-,Выход', await names());
    await key('ArrowDown', 40);
    await key('ArrowDown', 40);
    await key('Enter', 13);
    check('and works from the keyboard', await run(`JSON.stringify(calls.at(-1)) === '["choose",{"choice":"toggle"}]'`), await run(`JSON.stringify(calls.at(-1))`));

    await page.send('Page.navigate', { url: 'http://127.0.0.1:8080/setup.html' });
    await until(`document.querySelector('#folder')?.innerText.includes('Roaming')`);
    check('the installer names the whole path', await run(`document.querySelector('#folder').innerText === 'C:\\\\Users\\\\User\\\\AppData\\\\Roaming\\\\MusicHub'`), await run(`document.querySelector('#folder').innerText`));
    await click('#pick');
    await click('#shortcut');
    await click('#go');
    await until(`document.querySelector('#trouble').innerText.includes('Выберите другую')`);
    check('it tells how much room it takes', await run(`document.querySelector('#pick').innerText`) === 'Изменить путь установки (требуется 19 МБ)', await run(`document.querySelector('#pick').innerText`));
    check('it takes another folder and explains a refusal', await run(`JSON.stringify(calls.find(([name]) => name === 'install')[1]) === JSON.stringify({ folder: 'D:\\\\Программы\\\\MusicHub', shortcut: false, agent: navigator.userAgent }) && !document.querySelector('#go').disabled`), await run(`JSON.stringify(calls.at(-1))`));
    await click('#shortcut');
    await click('#go');
    await until(`!document.querySelector('#accounts').hidden && document.querySelectorAll('#logins .main').length === 1`);
    check('then it offers the sign-ins and knows who is signed in', await run(`document.querySelector('#logins').innerText`).then((text) => ['VK Музыка', 'Иван Иванов', 'ivan\n', 'Плюс активен', 'YouTube Music', 'Войти'].every((part) => text.includes(part))), await run(`document.querySelector('#logins').innerText`));
    await click('#logins .main');
    await until(`!document.querySelector('#logins .main')`);
    await click('#done');
    check('and starts the app from its folder', await run(`calls.at(-1)[0] === 'finish' && calls.at(-1)[1].folder.startsWith('D:') && document.querySelector('#done').innerText === 'Готово'`), await run(`JSON.stringify(calls.at(-1))`));
    await page.send('Page.navigate', { url: 'http://127.0.0.1:8080/setup.html?long' });
    await size(520, 590);
    await until(`document.querySelector('#pick')?.innerText.includes('МБ')`);
    await click('#go');
    await until(`document.querySelectorAll('#logins .in').length === 3`);
    const outside = await run(`[...document.querySelectorAll('#logins section')].flatMap((card) => [...card.querySelectorAll('*')].filter((node) => { const [all, part] = [card, node].map((one) => one.getBoundingClientRect()); return part.left < all.left || part.right > all.right || part.bottom > all.bottom; })).map((node) => node.innerText || node.tagName).join()`);
    check('long names stay inside their cards', !outside && await run(`document.querySelector('#done').getBoundingClientRect().bottom < innerHeight`), outside);
    await page.send('Page.navigate', { url: 'http://127.0.0.1:8080/setup.html?guest' });
    await until(`document.querySelector('#pick')?.innerText.includes('МБ')`);
    await click('#go');
    await until(`document.querySelectorAll('#logins .main').length === 3`);
    check('a new user may pass them over', await run(`document.querySelector('#done').innerText`) === 'Пропустить', await run(`document.querySelector('#done').innerText`));
  },

  async guest() {
    await open('?long');
    await click('#more button', 'Настройки');
    await until(`document.querySelectorAll('#settings .line .link').length === 3`);
    check('a long name leaves room for the button to sign out', await run(`[...document.querySelectorAll('#settings .line .link')].every((link) => link.getBoundingClientRect().right <= link.closest('.line').getBoundingClientRect().right + 1)`));
    await open('?guest');
    await until(`document.querySelector('.hero .main').innerText.includes('Войти')`);
    await menu('Моя музыка');
    await until(`document.querySelector('#page').innerText.includes('Войдите в VK')`);
    await wait(500);
    check('a refusal is not asked about again and again', await run(`calls.filter(([name]) => name === 'playlists').length <= 1 && calls.filter(([name, args]) => name === 'list' && args.source === 'collection').length === 1`));
  },
};

async function pictures() {
  const folder = new URL('../dist/pictures/', import.meta.url);
  mkdirSync(folder, { recursive: true });
  for (const style of ['glass', 'neon']) for (const theme of ['dark', 'light']) {
    const shot = async (name) => writeFileSync(new URL(`${style}-${theme}-${name}.png`, folder), await page.picture());
    await run(`localStorage.look = JSON.stringify({ style: '${style}', theme: '${theme}' })`);
    await open();
    await wait(500);
    await shot('home');
    await library();
    await click('.row', 'Новый день');
    await playing('Новый день');
    await wait(400);
    await shot('library');
    await click('#bar .now');
    await wait(900);
    await shot('player');
    await click('[aria-label="Свернуть плеер"]');
    const speakers = async (place) => {
      await click(`${place} .speaker`);
      await until(`document.querySelectorAll('.speakers label').length === 2`);
      await wait(200);
    };
    await speakers('#bar');
    await shot('speakers');
    await click('.speakers button', 'Продолжить');
    await until(`P.player.speaker && P.player.playing && !P.player.waiting`);
    await click('#bar .now');
    await speakers('#full .bottom');
    await shot('speaker-player');
    await click('.speakers button', 'Вернуть');
    await click('[aria-label="Свернуть плеер"]');
    await menu('Главная');
    await click('#more button', 'Настройки');
    await click('#query');
    await type('ночь');
    await until(`document.querySelectorAll('.group .row').length === 6`);
    await wait(200);
    await shot('search');
    for (const [width, height, small] of [[1200, 740, ''], [820, 560, '-small']]) {
      await size(width, height);
      await open();
      await click('#query');
      await type('снег');
      await until(`document.querySelectorAll('.group .row').length === 9`);
      await wait(200);
      await shot(`artists${small}`);
      await run(`document.querySelector('.tile.face').click()`);
      await until(`document.querySelectorAll('.row').length === 100`);
      await wait(200);
      await shot(`artist${small}`);
      await run(`document.querySelector('.shelf .tile:nth-child(3)').click()`);
      await until(`document.querySelectorAll('.row').length === 10`);
      await wait(200);
      await shot(`album${small}`);
      await library();
      await click('.tile', 'Друзья');
      await until(`document.querySelectorAll('.tile.face').length === 5`);
      await wait(200);
      await shot(`friends${small}`);
      await run(`document.querySelector('.tile.face').click()`);
      await until(`document.querySelectorAll('.row').length === 30`);
      await wait(200);
      await shot(`person${small}`);
    }
    await size(1200, 740);
  }
}

const limit = setTimeout(() => { console.log('too long'); process.exit(1); }, 240_000);
for (const [name, checks] of Object.entries(process.argv.includes('pictures') ? { pictures } : CHECKS)) {
  console.log(name);
  await open();
  await run(`localStorage.clear(), sessionStorage.clear()`);
  await open();
  await checks().catch((error) => check(name, false, error.message));
}
clearTimeout(limit);
for (const line of page.log) check('the console is clean', false, line);
console.log(failed ? `${failed} failed` : 'all passed');
chrome.kill();
server.close();
process.exit(failed ? 1 : 0);
