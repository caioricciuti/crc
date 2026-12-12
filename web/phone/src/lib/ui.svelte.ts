// What the page remembers about its own layout.

const KEY = 'sidebar';

class Ui {
  // Wide screens: the sessions beside the open one, or put away.
  pinned = $state(localStorage.getItem(KEY) !== 'closed');
  // Narrow screens: the sessions drawn over the open one.
  drawer = $state(false);

  toggle() {
    if (matchMedia('(min-width: 48rem)').matches) {
      this.pinned = !this.pinned;
      localStorage.setItem(KEY, this.pinned ? 'open' : 'closed');
    } else {
      this.drawer = !this.drawer;
    }
  }
}

export const ui = new Ui();
