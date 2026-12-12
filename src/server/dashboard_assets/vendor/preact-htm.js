// preact-htm.js — binds htm's template parser to Preact's hyperscript.
//
// Equivalent to the `htm/preact` entry of the htm package, without pulling in
// that package's own preact wrapper: 3 lines is the whole thing.
//   import { html } from 'htm/preact'
// resolves here through the import map in index.html.
import { h } from 'preact';
import htm from 'htm';

export const html = htm.bind(h);
export default html;
