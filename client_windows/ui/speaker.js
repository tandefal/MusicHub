/** «Играть на колонке»: the button in the players and the panel with the speakers of the Yandex account. */
import { h, icon, popup, tool } from './dom.js';
import { playHere, player, playOn } from './player.js';
import { invoke, on, state, write } from './store.js';

/** The account of Yandex knows the speakers. One that plays needs its button in any case: it is the way back. */
export const hasSpeakers = () => !!player.speaker || !!(state.settings.yandex && state.accounts.yandex);

/** Where the music plays, when it is not here: one element or none. */
export const there = () => (player.speaker ? [h('span.there', icon('speaker'), h('span.cut', `Играет на «${player.speaker.name}»`))] : []);

export function speakerButton() {
  const button = tool('speaker', '', (event) => {
    const { left, right } = button.getBoundingClientRect();
    speakers(event, { over: { left, right, top: button.closest('#bar, .bottom').getBoundingClientRect().top } });
  }, 'button.ghost.speaker');
  const draw = () => {
    button.hidden = !hasSpeakers();
    button.classList.toggle('on', !!player.speaker);
    button.title = button.ariaLabel = player.speaker ? `Играет на «${player.speaker.name}»` : 'Играть на колонке';
  };
  on('speaker accounts settings', draw);
  draw();
  return button;
}

/** The picked speaker takes the playing track over, or with `start` plays another one. The panel opens beside the pointer or stands
 *  `over` a button. */
export function speakers(event, { start, over }) {
  const node = h('div.speakers.pop', { role: 'dialog', 'aria-label': 'Играть на колонке', tabIndex: -1 });
  const pane = popup(event, node, over);
  let picked = player.speaker?.id ?? state.speaker;
  let [found, trouble, calling] = [null, null, false];

  const button = (name, run, spec = 'button.quiet') => h(spec, { type: 'button', onclick: run }, name);
  const send = async (to, anew) => {
    [calling, trouble] = [true, null];
    draw();
    try {
      await playOn(to, { anew, start });
      state.speaker = to.id;
      write('speaker', to.id);
      calling = false;
      return pane.close();
    } catch (error) {
      trouble = error.message;
    }
    calling = false;
    draw();
  };
  // Who closes the panel does not wait for the speaker any more, and it must not begin to play all of a sudden.
  pane.addEventListener('close', () => calling && invoke('hang_up'));
  const choice = () => {
    const to = found.find(({ id }) => id === picked) ?? found[0];
    return [
      h('div', { role: 'radiogroup', 'aria-label': 'Колонка' }, found.map((speaker) => h('label', icon('speaker'), h('span.cut', speaker.name),
        h('input', { type: 'radio', name: 'speaker', checked: speaker === to, disabled: calling, onchange: () => { picked = speaker.id; draw(); } })))),
      trouble && h('p.trouble', { role: 'alert' }, trouble),
      calling ? h('div.spin') : start ? button('Играть на колонке', () => send(to, true), 'button.main') : [
        to.id !== player.speaker?.id && button('Продолжить на колонке', () => send(to, false), 'button.main'),
        button('Играть на колонке с начала', () => send(to, true)),
      ],
    ];
  };
  const draw = () => {
    const here = node.contains(document.activeElement);
    node.replaceChildren(...h('div', h('h2', 'Играть на колонке'),
      h('p', player.speaker ? `Сейчас играет на «${player.speaker.name}»` : 'Компьютер и колонка должны быть в одной сети'),
      !found ? h('div.spin') : found.length ? choice()
        : [h('p.trouble', { role: 'alert' }, trouble ? `Не удалось получить список колонок. ${trouble}` : 'В аккаунте Яндекса нет колонок, которые можно найти в сети'), button('Повторить', load)],
      // Also without the list: there is no other way back.
      player.speaker && !start && !calling && button('Вернуть на компьютер', () => { pane.close(); playHere(); }, 'button.link')).childNodes);
    pane.place();
    // What was focused is gone, and the keyboard would start from the beginning of the window.
    if (here) (node.querySelector(':checked:enabled') ?? node.querySelector('button') ?? node).focus();
  };
  const load = async () => {
    [found, trouble] = [null, null];
    draw();
    try {
      found = await invoke('speakers');
    } catch (error) {
      [found, trouble] = [[], error.message];
    }
    draw();
  };
  node.focus();
  load();
}
