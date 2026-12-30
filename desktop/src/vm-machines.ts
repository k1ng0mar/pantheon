/* One list of machines for the VM panel: local VMs from Tart, with what each can do.
 * Pure, so the panel only renders. */
import type { Vm, VmStatus } from './vm-panel';

export type Machine = {
  /** A local VM's name. */
  key: string;
  name: string;
  os: string;
  running: boolean;
  /** Its screen can be shown and used here now. */
  live: boolean;
  desktop: boolean;
  detail: string;
  /** Local VMs running outside Pantheon must be restarted here to be seen. */
  elsewhere: boolean;
  canStart: boolean;
  local?: Vm;
};
export type CreateOption = { id: string; label: string; description: string };

const osName = (os: string) => os === 'darwin' ? 'macOS' : os === 'windows' ? 'Windows' : 'Linux';
const memory = (mb: number) => mb >= 1024 ? `${Math.round(mb / 1024)} GB` : `${mb} MB`;

export function machines(status: VmStatus | undefined): Machine[] {
  return (status?.vms ?? []).map((vm): Machine => ({
    key: vm.name, name: vm.name, os: vm.os, running: vm.running, live: vm.running && vm.attached, desktop: true,
    detail: `${osName(vm.os)} · ${memory(vm.memoryMb)} · ${vm.running ? (vm.attached ? 'Running' : 'Running elsewhere') : 'Stopped'}`,
    elsewhere: vm.running && !vm.attached, canStart: true, local: vm,
  }));
}

/** Things the New menu can make: local images once Tart is set up. */
export function createOptions(status: VmStatus | undefined): CreateOption[] {
  return status?.installed ? status.images.map(image => ({ id: `image:${image.id}`, label: image.name, description: `Local · ${image.downloadGb} GB download · ${memory(image.memoryMb)}` })) : [];
}
