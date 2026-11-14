'use client';
import { useEffect } from 'react';

export default function Next() {
  useEffect(() => {
    if (window.__work && window.__navStart !== undefined) window.__work.navs.push(+(performance.now() - window.__navStart).toFixed(2));
  }, []);
  return <p id="work-next">next page</p>;
}
