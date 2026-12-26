import { describe, it, expect } from 'vitest';
import { isPrivate, monitoredCount, netName, resolverName, runEstimateMs } from './format';
import type { Resolver } from './types';

const r = (id: string, extra: Partial<Resolver> = {}) => ({ id, ...extra }) as Resolver;

describe('monitoredCount', () => {
  it('leaves out ids the resolver list no longer has', () => {
    expect(monitoredCount([r('one'), r('two')], ['one', 'two', 'gone'])).toBe(2);
  });
  it('counts a folded custom entry as its row, once', () => {
    expect(monitoredCount([r('one', { custom_id: 'custom-1', aliases: ['custom-2'] })], ['custom-1', 'custom-2'])).toBe(1);
  });
});

describe('resolverName', () => {
  it('names a resolver that has left the list, and falls back to the id', () => {
    expect(resolverName([], 'cleanbrowsing-family')).toBe('CleanBrowsing Family');
    expect(resolverName([], 'mullvad')).toBe('Mullvad Unfiltered');
    expect(resolverName([], 'adguard')).toBe('AdGuard Default');
    expect(resolverName([], 'custom-9')).toBe('custom-9');
  });
});

describe('isPrivate', () => {
  it('is true for on-network addresses and false for public ones', () => {
    for (const ip of ['192.168.1.1', '10.0.0.53', '172.16.0.1', 'fd00::1', 'feb0::1']) expect(isPrivate(ip)).toBe(true);
    for (const ip of ['192.0.2.1', '2001:db8::1']) expect(isPrivate(ip)).toBe(false);
  });
});

describe('runEstimateMs', () => {
  const plan = { mode: 'accurate', samples: 60, tests: ['cached', 'uncached', 'tld'], probes: true, cdn: true, live: false } as Parameters<typeof runEstimateMs>[2];
  it('allows for the TLD spacing when a resolver has several transports, and for the route-filtering wait', () => {
    // A real run of 17 targets over 7 resolvers took 81 s.
    const s = runEstimateMs(17, 7, plan) / 1000;
    expect(s).toBeGreaterThan(65);
    expect(s).toBeLessThan(97);
  });
  it('grows with the transports per resolver', () => {
    expect(runEstimateMs(12, 3, plan)).toBeGreaterThan(runEstimateMs(12, 12, plan));
  });
});

describe('netName', () => {
  it('prefers the brand, then the registry name without its prefix', () => {
    expect(netName({ brand: 'Example Fiber', holder: 'AS-EXAMPLE - Example Networks LLC' })).toBe('Example Fiber');
    expect(netName({ brand: null, holder: 'AS-EXAMPLE - Example Networks LLC' })).toBe('Example Networks LLC');
    expect(netName({ holder: 'Example' })).toBe('Example');
    expect(netName({})).toBe('');
    expect(netName(null)).toBe('');
  });
});
