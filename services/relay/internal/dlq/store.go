package dlq

import (
	"context"
	"database/sql"
	"errors"
	"sort"
	"sync"
	"time"
)

// MemoryStore is an in-process Store used for tests and when no database is
// configured.
type MemoryStore struct {
	mu     sync.Mutex
	nextID int64
	events map[int64]*Event
	now    func() time.Time
}

// NewMemoryStore returns an empty MemoryStore.
func NewMemoryStore() *MemoryStore {
	return &MemoryStore{events: map[int64]*Event{}, now: time.Now}
}

// Push implements Store.
func (s *MemoryStore) Push(_ context.Context, ev Event) (Event, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	now := s.now().UTC()
	for _, e := range s.events {
		if e.EventID == ev.EventID && e.Status == StatusPending {
			e.AttemptCount++
			e.ErrorTrace = ev.ErrorTrace
			e.UpdatedAt = now
			return *e, nil
		}
	}
	s.nextID++
	ev.ID = s.nextID
	ev.Status = StatusPending
	if ev.AttemptCount <= 0 {
		ev.AttemptCount = 1
	}
	ev.CreatedAt, ev.UpdatedAt = now, now
	cp := ev
	s.events[ev.ID] = &cp
	return ev, nil
}

// List implements Store.
func (s *MemoryStore) List(_ context.Context, status string, limit int) ([]Event, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	out := make([]Event, 0, len(s.events))
	for _, e := range s.events {
		if status == "" || e.Status == status {
			out = append(out, *e)
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	if limit > 0 && len(out) > limit {
		out = out[:limit]
	}
	return out, nil
}

// Get implements Store.
func (s *MemoryStore) Get(_ context.Context, id int64) (Event, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	e, ok := s.events[id]
	if !ok {
		return Event{}, ErrNotFound
	}
	return *e, nil
}

// RecordAttempt implements Store.
func (s *MemoryStore) RecordAttempt(_ context.Context, id int64, trace string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	e, ok := s.events[id]
	if !ok {
		return ErrNotFound
	}
	e.AttemptCount++
	e.ErrorTrace = trace
	e.UpdatedAt = s.now().UTC()
	return nil
}

// MarkReplayed implements Store.
func (s *MemoryStore) MarkReplayed(_ context.Context, id int64) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	e, ok := s.events[id]
	if !ok {
		return ErrNotFound
	}
	e.Status = StatusReplayed
	e.UpdatedAt = s.now().UTC()
	return nil
}

// CountPending implements Store.
func (s *MemoryStore) CountPending(_ context.Context) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	n := 0
	for _, e := range s.events {
		if e.Status == StatusPending {
			n++
		}
	}
	return n, nil
}

// PostgresStore persists DLQ entries in the dlq_events table (migration 000004).
type PostgresStore struct {
	db *sql.DB
}

// NewPostgresStore returns a Store backed by db.
func NewPostgresStore(db *sql.DB) *PostgresStore { return &PostgresStore{db: db} }

const dlqColumns = `id, event_id, event_type, payload, error_trace, attempt_count, status, created_at, updated_at`

func scanEvent(row interface{ Scan(...any) error }) (Event, error) {
	var e Event
	err := row.Scan(&e.ID, &e.EventID, &e.EventType, &e.Payload, &e.ErrorTrace, &e.AttemptCount, &e.Status, &e.CreatedAt, &e.UpdatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return Event{}, ErrNotFound
	}
	return e, err
}

// Push implements Store.
func (s *PostgresStore) Push(ctx context.Context, ev Event) (Event, error) {
	row := s.db.QueryRowContext(ctx, `
		INSERT INTO dlq_events (event_id, event_type, payload, error_trace)
		VALUES ($1, $2, $3, $4)
		ON CONFLICT (event_id) WHERE status = 'pending'
		DO UPDATE SET attempt_count = dlq_events.attempt_count + 1,
		              error_trace = EXCLUDED.error_trace,
		              updated_at = NOW()
		RETURNING `+dlqColumns, ev.EventID, ev.EventType, ev.Payload, ev.ErrorTrace)
	return scanEvent(row)
}

// List implements Store.
func (s *PostgresStore) List(ctx context.Context, status string, limit int) ([]Event, error) {
	if limit <= 0 {
		limit = 100
	}
	rows, err := s.db.QueryContext(ctx, `
		SELECT `+dlqColumns+` FROM dlq_events
		WHERE ($1 = '' OR status = $1)
		ORDER BY id ASC LIMIT $2`, status, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []Event
	for rows.Next() {
		e, err := scanEvent(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, e)
	}
	return out, rows.Err()
}

// Get implements Store.
func (s *PostgresStore) Get(ctx context.Context, id int64) (Event, error) {
	return scanEvent(s.db.QueryRowContext(ctx, `SELECT `+dlqColumns+` FROM dlq_events WHERE id = $1`, id))
}

func execOne(res sql.Result, err error) error {
	if err != nil {
		return err
	}
	n, err := res.RowsAffected()
	if err != nil {
		return err
	}
	if n == 0 {
		return ErrNotFound
	}
	return nil
}

// RecordAttempt implements Store.
func (s *PostgresStore) RecordAttempt(ctx context.Context, id int64, trace string) error {
	return execOne(s.db.ExecContext(ctx, `
		UPDATE dlq_events SET attempt_count = attempt_count + 1, error_trace = $2, updated_at = NOW()
		WHERE id = $1`, id, trace))
}

// MarkReplayed implements Store.
func (s *PostgresStore) MarkReplayed(ctx context.Context, id int64) error {
	return execOne(s.db.ExecContext(ctx, `
		UPDATE dlq_events SET status = 'replayed', updated_at = NOW() WHERE id = $1`, id))
}

// CountPending implements Store.
func (s *PostgresStore) CountPending(ctx context.Context) (int, error) {
	var n int
	err := s.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM dlq_events WHERE status = 'pending'`).Scan(&n)
	return n, err
}
