import { cellText, cellWidth, CELL_WORDS } from './packed.js';

/** One text element per row. Only changed rows are written, and there are no cell elements. */
export class TextMirror {
  constructor(document) {
    this.element = document.createElement('div');
    this.element.className = 'terminal-text-mirror';
    this.element.setAttribute('role', 'region');
    this.element.setAttribute('aria-label', 'Terminal output');
    this.element.style.whiteSpace = 'pre';
  }

  update(frame) {
    const { element } = this;
    while (element.children.length > frame.rows) element.lastChild.remove();
    while (element.children.length < frame.rows) element.append(element.ownerDocument.createElement('div'));
    frame.changedRows.forEach((row, index) => {
      let text = '';
      for (let column = 0; column < frame.columns; column++) {
        const at = (index * frame.columns + column) * CELL_WORDS;
        if (cellWidth(frame.cells, at)) text += cellText(frame, at) || ' ';
      }
      // A line break keeps an empty row as tall as the others.
      element.children[row].textContent = text.trimEnd() || '\n';
    });
  }

  /** Keep the text for assistive technology while another surface shows it. */
  hide() {
    Object.assign(this.element.style, { position: 'absolute', width: '1px', height: '1px', margin: '-1px',
      overflow: 'hidden', clipPath: 'inset(50%)', pointerEvents: 'none' });
  }
}
