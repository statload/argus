import { useState, type FormEvent } from 'react';
import { ApiError } from '../api';
import { useAuth } from '../auth';
import { ArgusMark } from '../components/icons';
import { IS_MOCK } from '../env';

function loginErrorText(error: ApiError): string {
  if (error.code === 'invalid_credentials') return 'Wrong e-mail or password.';
  if (error.status === 429) return `Too many attempts. ${error.retryAfter ? `Try again in ${error.retryAfter} seconds.` : 'Wait a moment and try again.'}`;
  if (error.status === 0) return 'The server could not be reached. Check that it is running and try again.';
  return `Login failed: ${error.message} (${error.code})`;
}

/** A field of eyes, most of them open. Argus Panoptes kept watch with a hundred. */
function Eyes() {
  const eyes: Array<{ x: number; y: number; open: boolean }> = [];
  for (let row = 0; row < 9; row++) {
    for (let col = 0; col < 9; col++) {
      const n = row * 9 + col;
      eyes.push({ x: 40 + col * 84 + (row % 2) * 42, y: 40 + row * 62, open: (n * 7 + row * 3) % 11 !== 0 });
    }
  }
  return (
    <svg className="eyes" viewBox="0 0 760 560" preserveAspectRatio="xMidYMid slice" aria-hidden="true" focusable="false">
      <g fill="none" stroke="#fff" strokeWidth="1.4" strokeLinecap="round">
        {eyes.map((e, i) => (e.open ? (
          <g key={i} opacity={0.22 + ((i * 13) % 5) * 0.09}>
            <path d={`M${e.x - 22},${e.y} q22,-17 44,0 q-22,17 -44,0z`} />
            <circle cx={e.x} cy={e.y} r="4.6" fill="#fff" stroke="none" />
          </g>
        ) : (
          <path key={i} opacity="0.3" d={`M${e.x - 22},${e.y} q22,13 44,0`} strokeDasharray="3 4" />
        )))}
      </g>
    </svg>
  );
}

export function LoginPage() {
  const { login } = useAuth();
  const [email, setEmail] = useState(IS_MOCK ? 'deniz@atlas.example' : '');
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await login(email, password);
    } catch (err) {
      setError(err instanceof ApiError ? loginErrorText(err) : 'Login failed.');
      setBusy(false);
    }
  }

  return (
    <div className="login">
      <section className="login-art" aria-label="Argus">
        <Eyes />
        <div className="brand"><ArgusMark size={26} /> Argus</div>
        <div>
          <h1>See what failed, and how much of it you can trust.</h1>
          <p>Errors, crashes and sessions with the gaps left visible: dropped events, missing artifacts and broken traces are shown as missing, never smoothed over.</p>
        </div>
      </section>
      <main className="login-form">
        <h2>Log in</h2>
        <form onSubmit={submit} noValidate>
          <label className="field">
            <span>E-mail</span>
            <input className="input" type="email" name="email" autoComplete="username" required autoFocus value={email} onChange={(e) => setEmail(e.target.value)} />
          </label>
          <label className="field">
            <span>Password</span>
            <input className="input" type="password" name="password" autoComplete="current-password" required value={password} onChange={(e) => setPassword(e.target.value)} />
          </label>
          {error && <p className="form-error" role="alert">{error}</p>}
          <button type="submit" className="btn btn-primary" disabled={busy || !email || !password}>{busy ? 'Logging in…' : 'Log in'}</button>
        </form>
        {IS_MOCK
          ? <p className="muted" style={{ fontSize: 13 }}>Fixture mode: any password logs in, <span className="mono">wrong</span> is rejected.</p>
          : <p className="muted" style={{ fontSize: 13 }}>Accounts are created by an administrator with the Argus CLI.</p>}
      </main>
    </div>
  );
}
