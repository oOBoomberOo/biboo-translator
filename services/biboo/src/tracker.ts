import type TypedEventEmitter from "typed-emitter";
import EventEmitter from "events";

type TrackerEvents = {
	error: (error: Error) => void;
	tick: () => void;
};

type Tracker = TypedEventEmitter<TrackerEvents>;

export function createEventLoop(seconds: number): Tracker & { stop(): void } {
	const tracker = new EventEmitter() as Tracker;

	const interval = setInterval(() => {
		tracker.emit("tick");
	}, seconds * 1000);

	return Object.assign(tracker, { stop: () => clearInterval(interval) });
}
