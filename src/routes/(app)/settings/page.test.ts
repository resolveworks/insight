import { expect, it, vi } from 'vitest';
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { mockIPC } from '@tauri-apps/api/mocks';
import { invalidate } from '$app/navigation';
import type { OcrSettings } from '#lib/types/ocr.js';
import Page from './+page.svelte';
import { load } from './+page';

const settings: OcrSettings = {
	preferences: {
		engine: 'automatic',
		languages: [],
		tessdata: null,
		paddle_model: null,
	},
	tesseract_languages: ['eng', 'fra', 'chi_sim', 'enm'],
	paddle_languages: ['eng', 'fra', 'chi_sim'],
};

async function loadPage(depends = vi.fn()) {
	return {
		provider: {
			current: null,
			status: { family: null, model: null, error: null },
		},
		providerError: null,
		...(await load({ depends } as unknown as Parameters<typeof load>[0])),
	};
}

async function renderPage(depends = vi.fn()) {
	return render(Page, { props: { params: {}, data: await loadPage(depends) } });
}

it('loads stored preferences and shows both model pickers in Automatic', async () => {
	const reads = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'list_providers') return [];
		if (cmd === 'get_ocr_settings') {
			reads(args);
			return {
				...settings,
				preferences: {
					engine: 'automatic',
					languages: ['chi_sim', 'eng'],
					tessdata: 'best',
					paddle_model: 'v5_server',
				},
			} satisfies OcrSettings;
		}
	});
	const depends = vi.fn();
	await renderPage(depends);

	expect(depends).toHaveBeenCalledWith('app:ocr');
	expect(reads).toHaveBeenCalledWith({});
	expect(screen.getByLabelText('OCR engine')).toHaveDisplayValue('Automatic');
	expect(screen.getByLabelText('Tesseract language packs')).toHaveDisplayValue(
		'Best',
	);
	const paddleModel = screen.getByLabelText('PaddleOCR fallback model');
	expect(paddleModel).toHaveDisplayValue('PP-OCRv5 Server');
	expect(
		within(paddleModel)
			.getAllByRole('option')
			.map((option) => option.textContent),
	).toEqual([
		'Default',
		'PP-OCRv5 Mobile',
		'PP-OCRv5 Server',
		'PP-OCRv6 Tiny',
		'PP-OCRv6 Small',
		'PP-OCRv6 Medium',
	]);
	const languages = within(
		screen.getByRole('list', { name: 'Selected OCR languages' }),
	);
	const [primary, secondary] = languages.getAllByRole('listitem');
	expect(primary).toHaveTextContent('Chinese (Simplified) [chi_sim]');
	expect(secondary).toHaveTextContent('English');
	expect(
		screen.getByText(/Xberg uses the ordered list to choose/),
	).toBeInTheDocument();
});

it('switches the applicable model fields and uses the Paddle-only language catalog', async () => {
	const user = userEvent.setup();
	const write = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'list_providers') return [];
		if (cmd === 'get_ocr_settings') {
			return {
				...settings,
				preferences: {
					...settings.preferences,
					languages: ['enm', 'fra', 'eng'],
				},
			};
		}
		if (cmd === 'set_ocr_preferences') write(args);
	});
	await renderPage();

	const engine = screen.getByLabelText('OCR engine');
	await user.selectOptions(engine, 'Tesseract only');
	expect(screen.getByLabelText('Tesseract language packs')).toBeInTheDocument();
	expect(screen.queryByLabelText(/PaddleOCR.*model/)).not.toBeInTheDocument();
	expect(screen.getByLabelText('Add an OCR language')).toBeInTheDocument();
	await user.selectOptions(engine, 'PaddleOCR only');
	expect(
		screen.queryByLabelText('Tesseract language packs'),
	).not.toBeInTheDocument();
	expect(screen.getByLabelText('PaddleOCR model')).toBeInTheDocument();
	expect(
		screen.queryByLabelText('Add an OCR language'),
	).not.toBeInTheDocument();
	const language = screen.getByLabelText('OCR language');
	expect(language).toHaveDisplayValue('French');
	expect(
		within(language).queryByRole('option', { name: 'Middle English' }),
	).not.toBeInTheDocument();
	await user.selectOptions(language, 'Chinese (Simplified) [chi_sim]');
	await user.click(
		screen.getByRole('button', { name: 'Save OCR preferences' }),
	);
	expect(write).toHaveBeenCalledWith({
		preferences: {
			...settings.preferences,
			engine: 'paddleocr',
			languages: ['chi_sim'],
		},
	});
	await screen.findByText('OCR preferences saved.');
});

it('saves an ordered list and the requested models, then reads settings back', async () => {
	const user = userEvent.setup();
	let stored = settings;
	const write = Promise.withResolvers<void>();
	const saved = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'list_providers') return [];
		if (cmd === 'get_ocr_settings') return stored;
		if (cmd === 'set_ocr_preferences') {
			saved(args);
			return write.promise;
		}
	});
	const { rerender } = await renderPage();
	vi.mocked(invalidate).mockImplementationOnce(async () => {
		await rerender({ data: await loadPage() });
	});

	const add = screen.getByLabelText('Add an OCR language');
	await user.selectOptions(add, 'French');
	await user.selectOptions(add, 'Chinese (Simplified) [chi_sim]');
	await user.selectOptions(add, 'English');
	await user.click(
		screen.getByRole('button', {
			name: 'Remove Chinese (Simplified) [chi_sim]',
		}),
	);
	await user.click(screen.getByRole('button', { name: 'Move English up' }));
	await user.selectOptions(
		screen.getByLabelText('Tesseract language packs'),
		'Fast',
	);
	await user.selectOptions(
		screen.getByLabelText('PaddleOCR fallback model'),
		'PP-OCRv6 Medium',
	);
	await user.click(
		screen.getByRole('button', { name: 'Save OCR preferences' }),
	);

	const preferences = {
		...settings.preferences,
		languages: ['eng', 'fra'],
		tessdata: 'fast',
		paddle_model: 'v6_medium',
	} as const;
	expect(saved).toHaveBeenCalledWith({ preferences });
	expect(invalidate).not.toHaveBeenCalled();
	expect(screen.getByRole('button', { name: 'Saving…' })).toBeDisabled();

	// The load response, not the submitted draft, is the source of truth.
	stored = { ...settings, preferences: { ...preferences, languages: ['eng'] } };
	write.resolve();
	expect(await screen.findByText('OCR preferences saved.')).toBeInTheDocument();
	expect(invalidate).toHaveBeenCalledWith('app:ocr', true);
	const languages = within(
		screen.getByRole('list', { name: 'Selected OCR languages' }),
	);
	expect(languages.getAllByRole('listitem')).toHaveLength(1);
	expect(languages.getByRole('listitem')).toHaveTextContent('English');
});

it('submits empty languages and null models as Xberg defaults, and keeps edits if saving fails', async () => {
	const user = userEvent.setup();
	const write = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'list_providers') return [];
		if (cmd === 'get_ocr_settings') {
			return {
				...settings,
				preferences: {
					...settings.preferences,
					languages: ['eng'],
					tessdata: 'fast',
					paddle_model: 'v6_small',
				},
			};
		}
		if (cmd === 'set_ocr_preferences') {
			write(args);
			throw { code: 'io', message: 'Disk is read-only' };
		}
	});
	await renderPage();

	await user.click(screen.getByRole('button', { name: 'Remove English' }));
	const tessdata = screen.getByLabelText('Tesseract language packs');
	const paddleModel = screen.getByLabelText('PaddleOCR fallback model');
	await user.selectOptions(tessdata, 'Default');
	await user.selectOptions(paddleModel, 'Default');
	await user.click(
		screen.getByRole('button', { name: 'Save OCR preferences' }),
	);

	expect(await screen.findByRole('alert')).toHaveTextContent(
		'Disk is read-only',
	);
	expect(write).toHaveBeenCalledWith({ preferences: settings.preferences });
	expect(invalidate).not.toHaveBeenCalled();
	expect(tessdata).toHaveDisplayValue('Default');
	expect(paddleModel).toHaveDisplayValue('Default');
	expect(
		screen.getByRole('button', { name: 'Save OCR preferences' }),
	).toBeEnabled();
});

it('keeps the language model section usable when the OCR settings read fails', async () => {
	mockIPC((cmd) => {
		if (cmd === 'get_ocr_settings')
			throw { code: 'io', message: 'Unreadable settings' };
		if (cmd === 'list_providers') return ['openai/openai'];
		if (cmd === 'list_provider_models')
			return [{ id: 'gpt-test', name: 'Test model' }];
	});
	await renderPage();

	expect(screen.getByRole('alert')).toHaveTextContent('Unreadable settings');
	expect(screen.queryByLabelText('OCR engine')).not.toBeInTheDocument();
	expect(
		await screen.findByRole('option', { name: 'Test model' }),
	).toBeInTheDocument();
	expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled();
});

it('awaits rebuilding the global search index before refreshing document views or showing success', async () => {
	const user = userEvent.setup();
	const write = Promise.withResolvers<void>();
	const rebuild = vi.fn<(_args: unknown) => Promise<void>>(() => write.promise);
	mockIPC((cmd, args) => {
		if (cmd === 'list_providers') return [];
		if (cmd === 'get_ocr_settings') return settings;
		if (cmd === 'rebuild_search_index') return rebuild(args);
	});
	await renderPage();

	await user.click(
		screen.getByRole('button', { name: 'Rebuild search index' }),
	);
	const pending = screen.getByRole('button', { name: 'Rebuilding…' });
	expect(pending).toBeDisabled();
	await user.click(pending);
	expect(rebuild).toHaveBeenCalledExactlyOnceWith({});
	expect(screen.queryByText('Search index rebuilt.')).not.toBeInTheDocument();
	expect(invalidate).not.toHaveBeenCalled();

	write.resolve();
	expect(await screen.findByText('Search index rebuilt.')).toBeInTheDocument();
	expect(
		screen.getByRole('button', { name: 'Rebuild search index' }),
	).toBeEnabled();
	expect(invalidate).toHaveBeenCalledOnce();
	const [matches, keepState] = vi.mocked(invalidate).mock.calls[0];
	expect(keepState).toBe(true);
	if (typeof matches !== 'function')
		throw new Error('Expected a collection-view matcher');
	expect(matches(new URL('app:collection:first'))).toBe(true);
	expect(matches(new URL('app:collection:second'))).toBe(true);
	expect(matches(new URL('app:collections'))).toBe(true);
	expect(matches(new URL('app:ocr'))).toBe(false);
});

it('shows rebuild failures and lets the user try again', async () => {
	const user = userEvent.setup();
	const rebuild = vi.fn().mockRejectedValueOnce({
		code: 'internal_error',
		message: 'Disk is read-only',
	});
	mockIPC((cmd) => {
		if (cmd === 'list_providers') return [];
		if (cmd === 'get_ocr_settings') return settings;
		if (cmd === 'rebuild_search_index') return rebuild();
	});
	await renderPage();

	await user.click(
		screen.getByRole('button', { name: 'Rebuild search index' }),
	);
	expect(await screen.findByRole('alert')).toHaveTextContent(
		'Couldn’t rebuild the search index: Disk is read-only',
	);
	expect(screen.queryByText('Search index rebuilt.')).not.toBeInTheDocument();
	const retry = screen.getByRole('button', { name: 'Rebuild search index' });
	expect(retry).toBeEnabled();
	await user.click(retry);
	expect(await screen.findByText('Search index rebuilt.')).toBeInTheDocument();
	expect(screen.queryByRole('alert')).not.toBeInTheDocument();
});
