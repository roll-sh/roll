export type LinuxDistro = "arch" | "ubuntu" | "debian" | "fedora";

/** The distribution a browser on Linux names; most name none. */
export function linuxDistro(userAgent: string): LinuxDistro | null {
  const named = /Ubuntu|Debian|Fedora|Arch ?Linux/i.exec(userAgent)?.[0].toLowerCase();
  if (!named) return null;
  return named.startsWith("arch") ? "arch" : (named as LinuxDistro);
}
