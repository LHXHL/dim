//go:build !windows

package main

import (
	"errors"
	"os"
	"path/filepath"
	"syscall"
)

func isSharingViolation(error) bool { return false }

func mkdirPrivate(path string) error { return os.Mkdir(path, 0700) }

func readFileShared(path string) ([]byte, error) { return os.ReadFile(path) }

func replaceFile(from, to string) error { return os.Rename(from, to) }

func replaceDurably(from, to string) error {
	if err := os.Rename(from, to); err != nil {
		return err
	}
	dir, err := os.Open(filepath.Dir(to))
	if err != nil {
		return err
	}
	defer dir.Close()
	return dir.Sync()
}

func secureDirectory(path string) error {
	info, err := os.Lstat(path)
	if err != nil {
		return err
	}
	owner, ok := info.Sys().(*syscall.Stat_t)
	if !ok || !info.IsDir() || info.Mode().Perm()&0077 != 0 || int(owner.Uid) != os.Geteuid() {
		return errors.New("sharing directory must be private and owned by the current user")
	}
	return nil
}
