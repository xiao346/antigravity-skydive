import React from 'react';
import ReactDOM from 'react-dom/client';
import { CapsuleBar } from './CapsuleBar';
import { OverlayCanvas } from './OverlayCanvas';
import './styles.css';

const params = new URLSearchParams(window.location.search);
const view = params.get('view') ?? 'capsule';

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    {view === 'overlay' ? <OverlayCanvas /> : <CapsuleBar />}
  </React.StrictMode>,
);
