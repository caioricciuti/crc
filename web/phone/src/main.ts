import { mount } from 'svelte';
import './app.css';
import App from './App.svelte';
import { link } from '$lib/link.svelte';

const target = document.getElementById('app');
if (!target) throw new Error('no place for the page');
mount(App, { target });
link.start();
