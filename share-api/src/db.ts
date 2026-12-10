import { MongoClient, type Collection, type Db } from 'mongodb';
import type { CardKind, ServiceKey, ServiceLinks, ShareCard, TrackItem } from './types.js';

export interface CardDoc {
	_id: string;
	id: string;
	slug: string;
	dedup_key: string;
	kind: CardKind;
	title: string;
	artist: string;
	album: string | null;
	duration_ms: number | null;
	isrc: string | null;
	cover_url: string | null;
	seed_argb: number;
	links: ServiceLinks;
	tracks: TrackItem[];
	created_at: Date;
	updated_at: Date;
	resolved_at?: Date;
	views: number;
}

export interface StoredCardWithMeta {
	card: ShareCard;
	resolvedAt: number;
}

let client: MongoClient | null = null;
let database: Db | null = null;
let cardsCol: Collection<CardDoc> | null = null;

function getMongoUri(): string {
	return (process.env.MONGODB_URI || 'mongodb://mongodb:27017/music_nikgob?authSource=admin').trim();
}

export async function initDb(): Promise<Db> {
	if (database && cardsCol) return database;
	const uri = getMongoUri();
	client = new MongoClient(uri, {
		maxPoolSize: 10,
		serverSelectionTimeoutMS: 5000
	});
	await client.connect();
	const dbName = process.env.MONGODB_DB?.trim() || undefined;
	database = client.db(dbName);
	cardsCol = database.collection<CardDoc>('cards');

	await Promise.all([
		cardsCol.createIndex({ dedup_key: 1 }, { unique: true, name: 'idx_dedup_key' }),
		cardsCol.createIndex({ slug: 1 }, { unique: true, name: 'idx_slug' }),
		cardsCol.createIndex({ kind: 1, created_at: -1 }, { name: 'idx_kind_created' })
	]);
	return database;
}

export async function pingDb(): Promise<void> {
	const db = await initDb();
	await db.command({ ping: 1 });
}

function getCollection(): Collection<CardDoc> {
	if (!cardsCol) throw new Error('MongoDB not initialized');
	return cardsCol;
}

function docToCard(doc: CardDoc): ShareCard {
	return {
		id: doc.id,
		slug: doc.slug,
		kind: doc.kind,
		title: doc.title,
		artist: doc.artist,
		album: doc.album ?? null,
		duration_ms: doc.duration_ms ?? null,
		isrc: doc.isrc ?? null,
		cover_url: doc.cover_url ?? null,
		seed_argb: doc.seed_argb >>> 0,
		links: doc.links ?? {},
		tracks: doc.tracks ?? [],
		created_at: doc.created_at instanceof Date ? doc.created_at.getTime() : Number(doc.created_at) || Date.now()
	};
}

export async function findCardById(id: string): Promise<ShareCard | null> {
	const doc = await getCollection().findOne({ _id: id });
	return doc ? docToCard(doc) : null;
}

export async function findCardBySlug(slug: string): Promise<ShareCard | null> {
	const doc = await getCollection().findOne({ slug: slug.toLowerCase() });
	return doc ? docToCard(doc) : null;
}

export async function findCardByDedupKey(dedupKey: string): Promise<StoredCardWithMeta | null> {
	const doc = await getCollection().findOne({ dedup_key: dedupKey });
	if (!doc) return null;
	const resolvedAt =
		doc.resolved_at instanceof Date
			? doc.resolved_at.getTime()
			: doc.updated_at instanceof Date
				? doc.updated_at.getTime()
				: 0;
	return { card: docToCard(doc), resolvedAt };
}

export async function slugExists(slug: string): Promise<boolean> {
	const found = await getCollection().findOne({ slug: slug.toLowerCase() }, { projection: { _id: 1 } });
	return Boolean(found);
}

export async function insertCard(
	card: ShareCard,
	dedupKey: string,
	opts?: { resolved?: boolean }
): Promise<ShareCard> {
	const now = new Date();
	const doc: CardDoc = {
		_id: card.id,
		id: card.id,
		slug: card.slug.toLowerCase(),
		dedup_key: dedupKey,
		kind: card.kind,
		title: card.title,
		artist: card.artist,
		album: card.album,
		duration_ms: card.duration_ms,
		isrc: card.isrc,
		cover_url: card.cover_url,
		seed_argb: card.seed_argb >>> 0,
		links: card.links,
		tracks: card.tracks,
		created_at: now,
		updated_at: now,
		resolved_at: opts?.resolved === false ? new Date(0) : now,
		views: 0
	};
	await getCollection().insertOne(doc);
	return { ...card, slug: doc.slug, created_at: now.getTime() };
}

/**
 * Atomically enriches missing fields on an existing card without clobbering
 * concurrent link updates or child `tracks.$.card_id` pointers.
 */
export async function enrichCardAtomic(
	id: string,
	patch: {
		links?: ServiceLinks;
		tracksIfEmpty?: TrackItem[];
		coverUrlIfMissing?: string | null;
		seedArgbIfBaseline?: number;
		baselineSeedArgb?: number;
		albumIfMissing?: string | null;
		durationIfMissing?: number | null;
		isrcIfMissing?: string | null;
		markResolved?: boolean;
	}
): Promise<ShareCard | null> {
	const col = getCollection();
	const now = new Date();

	if (patch.links) {
		for (const [k, v] of Object.entries(patch.links) as Array<[ServiceKey, string]>) {
			if (!v) continue;
			await col.updateOne(
				{ _id: id, [`links.${k}`]: { $exists: false } },
				{ $set: { [`links.${k}`]: v, updated_at: now } }
			);
		}
	}

	if (patch.coverUrlIfMissing) {
		await col.updateOne(
			{ _id: id, $or: [{ cover_url: null }, { cover_url: '' }] },
			{ $set: { cover_url: patch.coverUrlIfMissing, updated_at: now } }
		);
	}

	if (
		patch.seedArgbIfBaseline !== undefined &&
		patch.baselineSeedArgb !== undefined &&
		(patch.seedArgbIfBaseline >>> 0) !== (patch.baselineSeedArgb >>> 0)
	) {
		await col.updateOne(
			{ _id: id, $or: [{ seed_argb: patch.baselineSeedArgb >>> 0 }, { seed_argb: 0 }, { seed_argb: { $exists: false } }] },
			{ $set: { seed_argb: patch.seedArgbIfBaseline >>> 0, updated_at: now } }
		);
	}

	if (patch.albumIfMissing) {
		await col.updateOne(
			{ _id: id, $or: [{ album: null }, { album: '' }] },
			{ $set: { album: patch.albumIfMissing, updated_at: now } }
		);
	}

	if (patch.durationIfMissing && patch.durationIfMissing > 0) {
		await col.updateOne(
			{ _id: id, $or: [{ duration_ms: null }, { duration_ms: { $lte: 0 } }] },
			{ $set: { duration_ms: patch.durationIfMissing, updated_at: now } }
		);
	}

	if (patch.isrcIfMissing) {
		await col.updateOne(
			{ _id: id, $or: [{ isrc: null }, { isrc: '' }] },
			{ $set: { isrc: patch.isrcIfMissing, updated_at: now } }
		);
	}

	if (patch.tracksIfEmpty && patch.tracksIfEmpty.length > 0) {
		await col.updateOne(
			{ _id: id, tracks: { $size: 0 } },
			{ $set: { tracks: patch.tracksIfEmpty, updated_at: now } }
		);
	}

	if (patch.markResolved) {
		await col.updateOne({ _id: id }, { $set: { resolved_at: now } });
	}

	return await findCardById(id);
}

export async function findCardsWithBaselineSeed(baselineSeedArgb: number): Promise<ShareCard[]> {
	const docs = await getCollection()
		.find({
			cover_url: { $type: 'string', $ne: '' },
			seed_argb: baselineSeedArgb >>> 0
		})
		.limit(200)
		.toArray();
	return docs.map(docToCard);
}

export async function linkChildTrackCard(parentId: string, trackIndex: number, childCardId: string): Promise<void> {
	await getCollection().updateOne(
		{ _id: parentId, 'tracks.index': trackIndex },
		{
			$set: {
				'tracks.$.card_id': childCardId,
				updated_at: new Date()
			}
		}
	);
}

export function recordView(id: string): void {
	getCollection()
		.updateOne({ _id: id }, { $inc: { views: 1 } })
		.catch(() => {
			// Non-critical counter update
		});
}
